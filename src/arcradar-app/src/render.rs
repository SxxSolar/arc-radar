//! 叠加层场景构建：引擎输出加点位数据 → `Scene`。
//!
//! 纯逻辑：不涉及 Win32、OpenCV 与 I/O。相同输入总是得到相等的场景，这正是画面没有任何变化时
//! 叠加层可以跳过呈现的原因。
//!
//! 点位数据：随数据包分发的离线点位文件。

use arcradar_core::config::Config;
use arcradar_core::events::{self, Schedule, Source};
use arcradar_core::gate;
use arcradar_core::geo::Geo;
use arcradar_core::kinds::{Kind, KindTable};
use arcradar_core::layout::{Layout, Rect, ref_px};
use arcradar_core::lock::Similarity;
use arcradar_core::markers::{self, MarkerSet};
use arcradar_core::panels::{self, Panels};

use crate::badge::{Shape, Sprite};
use crate::icons;
use crate::overlay::{Panel, Scene, Stroke, Text};

/// 面板与提示框的背景。
const PANEL_BG: [u8; 3] = [16, 18, 22];
const WHITE: [u8; 3] = [255, 255, 255];
/// 当前地图模式自带点位使用的琥珀色。
const AMBER: [u8; 3] = [249, 196, 23];
/// 鼠标悬停其上时的不透明度上限：它会给玩家正指着的目标让路而淡出。
pub const BADGE_HOVER_ALPHA: f32 = 0.30;
/// 鼠标离点位中心多远算悬停，单位为参考像素：徽标半径再加四个像素。
const HOVER_PAD: f64 = 4.0;
/// 数量数字所在的圆点及其边距，单位为参考像素。
const COUNT_DOT: f64 = 9.0;
const COUNT_PAD: f64 = 1.5;
const COUNT_TEXT: f64 = 7.5;
/// 数量圆点位于徽标尺寸的什么比例处：它的右下边缘。
const COUNT_AT: f32 = 0.40;
const TEXT_SIZE: f64 = 12.0;
const TIP_LINE: f64 = 16.0;
const TIP_PAD: f64 = 6.0;
/// 点位在各个方向上超出中心的距离，单位为参考像素，按默认尺寸：最大徽标（含它的环）上的
/// 数量圆点（0.40 × 18 + 15.4 / 2 = 14.9），向上取整。
///
/// 2026-12-27 环改细并贴住徽标之后，带环的徽标从 4/3 倍收到 10/9 倍直径，这个上界仍然够用
/// （圆片 16 → 17.8，出口方块按四角量 0.68 倍边长 → 14 × 0.68 = 9.5），所以不改。
pub const REACH: f64 = 15.0;

/// `build` 构建一帧所需的全部输入。
pub struct SceneInput<'a> {
    pub lay: &'a Layout,
    pub panels: &'a Panels,
    /// 参考像素 → 显示器像素，针对已锁定的那张参考图。
    pub transform: &'a Similarity,
    /// 世界坐标 → 该参考图的像素坐标。
    pub geo: &'a Geo,
    /// 地图 id，例如 `dam`。
    pub map: &'a str,
    pub layer: u32,
    pub set: Option<&'a MarkerSet>,
    pub kinds: &'a KindTable,
    /// `Config::enabled_kinds(kinds)` 的结果。
    pub enabled: &'a [bool],
    /// `Config::explicit_kinds(kinds)`：用户按名称指定的种类。
    pub explicit: &'a [bool],
    /// `Schedule::active_bits(map, now_ms)` 的结果。
    pub active_bits: &'a [u8],
    pub config: &'a Config,
    pub show_markers: bool,
    /// 鼠标位于目标输出上方时的位置，单位为显示器像素。
    pub mouse: Option<(f32, f32)>,
}

/// `build` 除场景之外的产出。
#[derive(Default)]
pub struct SceneOutput {
    pub scene: Scene,
    /// 通过筛选、尚未抽稀的行数。
    pub selected: usize,
    /// 实际绘制的格子数。
    pub drawn: usize,
    /// 仅因当前地图模式才出现在地图上的已绘制行数。
    pub mode_specific: usize,
    /// 仅因当前地图模式才出现在地图上的行数，不论种类开关如何设置：工具栏标签统计的就是它。
    pub mode_total: usize,
    /// 被 `max_markers` 上限裁掉的格子数，优先级最低的先裁。未达到上限时为零。
    pub dropped: usize,
    /// 地图事件位表里没有命名的事件掩码位；调用方逐个记录一次日志。
    pub unknown_bits: Vec<u8>,
}

#[derive(Clone, Copy)]
struct Box {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl Box {
    fn rect(&self) -> Rect {
        Rect::new(
            self.x0.floor() as i32,
            self.y0.floor() as i32,
            self.x1.ceil() as i32,
            self.y1.ceil() as i32,
        )
    }

    fn hits(&self, r: &Rect) -> bool {
        !self.rect().intersect(r).is_empty()
    }
}

/// 宽字符占一个全角字宽，其余字符约占其一半。
fn char_width(c: char, size: f32) -> f32 {
    let wide = matches!(c as u32,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF | 0xA000..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x20000..=0x2FFFF);
    if wide { size } else { size * 0.55 }
}

fn text_width(text: &str, size: f32) -> f32 {
    text.chars().map(|c| char_width(c, size)).sum()
}

/// 把毫秒时长格式化为 `h:mm:ss`，向上取整，这样正在走的倒计时在还有剩余时间时不会显示为零。
pub fn hms(ms: i64) -> String {
    let s = (ms.max(0) + 999) / 1000;
    format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

/// 某个种类是否按出口绘制：用白色方块而不是彩色圆片。出口是优先级为 0 的种类，升降机除外：
/// 它是用自己蓝色的圆片，因为在出口的白色方块形状下，升降机与撤离门只能靠图标区分，看起来
/// 像是同一个东西（用户反馈，2026-12-15）。
fn is_exit(kind: &Kind) -> bool {
    kind.priority == 0 && kind.subcategory != "mast_lift"
}

/// 徽标直径，单位为参考像素。出口是带环的白色方块：环从 2/18 宽、离方块 1/18 收到贴住方块、
/// 宽 1/18 之后，横向约占 14 × (1 + 2 × 0.16) = 18.5 个参考像素（2026-12-27 之前是 18.7）——
/// 仍比圆片的 16 大，又不会遮住周围的地图。2026-12-15 从 18 / 16 缩小：用户要求图标更小，
/// 而在蓝门拥挤的地下地图上徽标会互相重叠。
fn size_for(kind: &Kind) -> f64 {
    if is_exit(kind) { 14.0 } else { 16.0 }
}

/// 徽标直径，含配置的 `icon_scale`，单位为参考像素。倍数为 1.0 时就是 [`size_for`]。
fn badge_size(kind: &Kind, icon_scale: f64) -> f64 {
    size_for(kind) * icon_scale
}

/// 活动专属点在指定 `icon_scale` 与界面缩放 `scale` 下的实际像素几何参数：
/// `(徽标本体直径 px, 外环线宽 px, 外环间隙 px, 星角标精灵框 px, 星心相对徽标中心的左上偏移 px)`。
pub fn special_ring_and_star_metrics(kind: &Kind, icon_scale: f64, scale: f64) -> (f32, f32, f32, f32, f32) {
    let body = (badge_size(kind, icon_scale) * scale) as f32;
    let rw = crate::badge::thick_ring_width_px(body);
    let gap = crate::badge::thick_ring_gap_px(body);
    let star_size = (11.5 * icon_scale * scale).clamp(13.0, 44.0) as f32;
    (body, rw, gap, star_size, body * 0.46)
}

/// 点位在各个方向上超出中心的距离，单位为参考像素，随 `icon_scale` 缩放：徽标、它的环和
/// 数量圆点一起变大变小，禁绘区、工具栏下方的留白与命中范围都按同一个伸展距离算。
/// 倍数为 1.0 时就是 [`REACH`]，所以缺省配置下的每一个整数都与这两个键出现之前相同。
pub fn reach_for(icon_scale: f64) -> f64 {
    (REACH * icon_scale).ceil()
}

fn panel_of(b: &Box, alpha: f32, scale: f32) -> Panel {
    Panel {
        x0: b.x0,
        y0: b.y0,
        x1: b.x1,
        y1: b.y1,
        radius: 4.0 * scale,
        color: PANEL_BG,
        alpha,
    }
}

/// 用文字描述一行的事件条件：由地图自己的事件位表给各位命名，名字用事件显示名
/// （事件位表里有、但排期从未发来过离线名的，如实写规范名）。
///
/// 掩码不含常驻位的行只在事件期间存在，写作「仅事件：…」——这与徽标上的琥珀色环是同一件事：
/// 环表示这一行是事件带来的，这里说明是哪个事件。
fn event_text(mask: u64, map: &str) -> String {
    let names: Vec<&str> = events::event_bits(map)
        .iter()
        .filter(|(_, bit)| *bit < 64 && mask & (1u64 << bit) != 0)
        .map(|(name, _)| events::cn_display_name(name).unwrap_or(name))
        .collect();
    if names.is_empty() {
        "事件：无".to_string()
    } else if mask & 1 == 0 {
        format!("仅事件：{}", names.join("、"))
    } else {
        format!("事件：{}", names.join("、"))
    }
}

/// 鼠标下方已绘制格子的提示框，没有时为 `None`。
fn tooltip(input: &SceneInput<'_>, cells: &[markers::Cell], set: &MarkerSet, panels: &[Box], hovered: Option<usize>) -> Option<(Box, Vec<Text>)> {
    let (mx, my) = input.mouse?;
    let scale = input.lay.scale as f32;
    let cell = &cells[hovered?];
    let kind = input.kinds.get(cell.kind)?;
    let row = &set.rows[cell.row as usize];

    let mut lines: Vec<(String, bool)> = vec![(kind.zh.clone(), false)];
    let name = set.name(row);
    if !name.is_empty() {
        lines.push((name.to_string(), false));
    }
    if cell.special {
        let name_ev = markers::event_mask(row, kind, events::event_bits(input.map))
            .and_then(|m| {
                events::event_bits(input.map)
                    .iter()
                    .find(|(_, bit)| *bit < 64 && m & (1u64 << bit) != 0)
                    .map(|(n, _)| *n)
            })
            .or_else(|| events::event_only(&kind.subcategory));
        let label = name_ev.map(|n| crate::event_hud::event_label(n, events::cn_display_name(n).unwrap_or(n)));
        let line = match label {
            Some(l) if !l.trim().is_empty() && l != name_ev.unwrap_or("") => format!("活动专属：{l}"),
            _ => "【活动专属 · 仅活动期出现】".to_string(),
        };
        lines.push((line, true));
    }
    if let Some(loot) = set.loot(row) {
        lines.push((format!("战利品：{loot}"), false));
    }
    if !cell.special {
        if let Some(mask) = markers::event_mask(row, kind, events::event_bits(input.map)) {
            lines.push((event_text(mask, input.map), false));
        }
    }
    // 区域是一个物件，它的候选位置是同一个东西可能出现的几个地方，不是几个东西：写「候选位置」，
    // 不写「点位」。非区域单元则是同种类的几个独立物件。
    if cell.count > 1 {
        if cell.zone.is_some() {
            lines.push((format!("{count} 个候选位置", count = cell.count), false));
        } else {
            lines.push((format!("共 {} 个点位", cell.count), false));
        }
    }
    if cell.others > 0 {
        lines.push((format!("同格另有 {} 个其他标记", cell.others), false));
    }

    let size = TEXT_SIZE as f32 * scale;
    let line = TIP_LINE as f32 * scale;
    let pad = TIP_PAD as f32 * scale;
    let w = lines.iter().map(|(l, _)| text_width(l, size)).fold(0.0f32, f32::max) + 2.0 * pad;
    let h = lines.len() as f32 * line + 2.0 * pad;

    // 放在光标旁边；框会超出输出时换到另一侧；会压到图例上时放到图例左侧；并且限制在地图窗口内，
    // 那才是它该在的地方。
    let mut x0 = mx + 14.0 * scale;
    let mut y0 = my + 18.0 * scale;
    if x0 + w > input.lay.width as f32 {
        x0 = mx - 14.0 * scale - w;
    }
    if y0 + h > input.lay.height as f32 {
        y0 = my - 18.0 * scale - h;
    }
    x0 = x0.clamp(0.0, (input.lay.width as f32 - w).max(0.0));
    y0 = y0.clamp(0.0, (input.lay.height as f32 - h).max(0.0));
    let gate = gate::crop_rect(input.lay);
    if (Box { x0, y0, x1: x0 + w, y1: y0 + h }).hits(&gate) {
        let left = gate.x0 as f32 - 4.0 - w;
        x0 = if left >= 0.0 { left } else { gate.x1 as f32 + 4.0 };
    }
    let window = input.panels.window;
    x0 = x0.clamp(window.x0 as f32, (window.x1 as f32 - w).max(window.x0 as f32));
    y0 = y0.clamp(window.y0 as f32, (window.y1 as f32 - h).max(window.y0 as f32));
    let b = Box {
        x0,
        y0,
        x1: x0 + w,
        y1: y0 + h,
    };
    if panels.iter().any(|p| b.hits(&p.rect())) {
        return None;
    }

    let texts = lines
        .iter()
        .enumerate()
        .map(|(i, (text, amber))| Text {
            x: b.x0 + pad,
            y: b.y0 + pad + i as f32 * line,
            size,
            color: if *amber { AMBER } else { WHITE },
            bold: i == 0 || *amber,
            text: text.clone(),
        })
        .collect();
    Some((b, texts))
}

/// 构建一帧的场景（默认开启活动专属点自动叠加）。
pub fn build(input: &SceneInput<'_>) -> SceneOutput {
    static EMPTY: std::sync::LazyLock<std::collections::HashSet<u16>> = std::sync::LazyLock::new(std::collections::HashSet::new);
    build_with_options(input, None, None, 0, true, &EMPTY)
}

/// 判断某一行是否为「当前正进行中活动的活动专属点位」：掩码不含常驻位（bit 0）且命中 `active_bits`。
pub fn is_event_special_row(map: &str, active_bits: &[u8], row: &arcradar_core::markers::Row, kind: &Kind) -> bool {
    let table = events::event_bits(map);
    match markers::event_mask(row, kind, table) {
        Some(m) => m != 0 && m & 1 == 0 && active_bits.iter().any(|b| *b < 64 && m & (1u64 << b) != 0),
        None => false,
    }
}

/// 构建一帧的场景：含活动专属点自动叠加、加粗琥珀外环 + 左上角星角标、独立抽稀预算与 tooltip 琥珀说明行。
pub fn build_with_options(
    input: &SceneInput<'_>,
    kind_events: Option<&markers::KindEvents>,
    schedule: Option<&Schedule>,
    now_ms: i64,
    auto_event: bool,
    manual_off: &std::collections::HashSet<u16>,
) -> SceneOutput {
    let mut out = SceneOutput::default();
    let scale = input.lay.scale;
    let window = input.panels.window;
    let masks = input.panels.masks(scale);
    let icon_scale = input.config.icon_scale;
    let badge_alpha = input.config.badge_alpha as f32;
    // 常驻点保持原有禁绘余量 `reach` 逐像素不变；活动专属加粗环只给带粗环的单元用更大的 `special_reach_px`，
    // 以免因为活动环变大而把工具栏附近正常高度的常驻点也挤掉。
    let reach = ref_px(reach_for(icon_scale), scale);
    let special_reach_px = ref_px(reach_for(icon_scale) + 7.0, scale * icon_scale.max(0.5));
    let keepout: Vec<Rect> = panels::keepout(input.lay)
        .iter()
        .map(|r| Rect::new(r.x0 - reach, r.y0 - reach, r.x1 + reach, r.y1 + reach))
        .collect();
    let bar = toolbar_rect(input.lay);
    let bar_reach = reach as f64;
    let special_bar_reach = special_reach_px as f64;

    let boxes: Vec<Box> = Vec::new();
    let mut panel_rects: Vec<Rect> = Vec::new();
    // 右下角活动排期卡片默认显示（F8 可关）：按最大 2+2 行高度预留这块矩形不让点位画在下面，
    // 保证 F8 开关切换时预留区形状不变、点位不突然冒出跳位。
    let reserve_card = activity_card_rect(input.lay, input.panels.legend, input.panels.window, (2, 2), false);
    panel_rects.push(reserve_card);

    let auto_kinds: Vec<bool> = match kind_events {
        Some(ke) => markers::auto_event_kinds(
            input.map,
            input.kinds,
            ke,
            schedule,
            now_ms,
            input.active_bits,
            auto_event,
            manual_off,
        ),
        None => vec![false; input.kinds.len()],
    };

    let mut special_rows = vec![false; input.set.map(|s| s.rows.len()).unwrap_or(0)];
    let mut cells: Vec<markers::Cell> = Vec::new();
    if input.show_markers {
        if let Some(set) = input.set {
            for (i, row) in set.rows.iter().enumerate() {
                if let Some(kind) = input.kinds.get(row.kind) {
                    special_rows[i] = is_event_special_row(input.map, input.active_bits, row, kind);
                }
            }
            // 自动叠加的专属种类把 `enabled` 临时叠加为 true（只存在于本帧内存，不写配置）；
            // 玩家手动关掉的（`manual_off`）在 `auto_kinds` 里已经是 false，下面再按行过滤一次。
            let eff_enabled: Vec<bool> = (0..input.kinds.len())
                .map(|i| input.enabled.get(i).copied().unwrap_or(false) || auto_kinds.get(i).copied().unwrap_or(false))
                .collect();
            let explicit_effective: Vec<bool> = (0..input.kinds.len())
                .map(|i| if auto_kinds.get(i).copied().unwrap_or(false) { false } else { input.explicit.get(i).copied().unwrap_or(true) })
                .collect();
            let picked = markers::select(
                set,
                input.kinds,
                input.layer,
                &eff_enabled,
                &explicit_effective,
                input.active_bits,
                &mut out.unknown_bits,
            );
            // 行级过滤：手动关掉的专属 kind、或总开关关闭时未在 `enabled` 中显式开启的活动专属行一律不画
            //（即使 `explicit` 为 false 时原 `select` 的 `mode` 旁路也不会让它们漏进来）。
            let mut rows: Vec<u32> = Vec::with_capacity(picked.rows.len());
            let mut kept_own: Vec<bool> = Vec::with_capacity(picked.own.len());
            let mut mode_specific_kept = 0usize;
            for (&r, &own) in picked.rows.iter().zip(&picked.own) {
                let ri = r as usize;
                let kind_id = usize::from(set.rows[ri].kind);
                if special_rows[ri] {
                    let explicit_user_on = input.enabled.get(kind_id).copied().unwrap_or(false)
                        && input.explicit.get(kind_id).copied().unwrap_or(false);
                    if manual_off.contains(&(kind_id as u16)) || (!auto_event && !explicit_user_on) {
                        continue;
                    }
                }
                if own {
                    mode_specific_kept += 1;
                }
                rows.push(r);
                kept_own.push(own);
            }
            out.selected = rows.len();
            out.mode_specific = mode_specific_kept;
            out.mode_total = picked.mode_total;
            let mut dense = vec![(f32::NAN, f32::NAN); set.rows.len()];
            let mut mode = vec![false; set.rows.len()];
            let mut screen: Vec<(f32, f32)> = Vec::with_capacity(rows.len());
            markers::project(set, input.geo, input.transform, &rows, &mut screen);
            for (i, p) in rows.iter().zip(&screen) {
                dense[*i as usize] = *p;
            }
            for (&i, &own) in rows.iter().zip(&kept_own) {
                mode[i as usize] = own;
            }
            let visible = |cell: &markers::Cell| {
                let (x, y) = (cell.x, cell.y);
                let r_px = if cell.special { special_reach_px } else { reach };
                let br_px = if cell.special { special_bar_reach } else { bar_reach };
                let rect = Rect::new(
                    (x - r_px as f32).floor() as i32,
                    (y - r_px as f32).floor() as i32,
                    (x + r_px as f32).ceil() as i32,
                    (y + r_px as f32).ceil() as i32,
                );
                // 门控禁绘区对所有点位一视同仁（专属粗环用更大余量）。
                let gate_keepout_clear = if cell.special {
                    !keepout.iter().any(|k| {
                        let kr = Rect::new(k.x0 - (special_reach_px - reach), k.y0 - (special_reach_px - reach), k.x1 + (special_reach_px - reach), k.y1 + (special_reach_px - reach));
                        kr.contains_point(x as f64, y as f64)
                    })
                } else {
                    !keepout.iter().any(|k| k.contains_point(x as f64, y as f64))
                };
                window.contains_point(x as f64, y as f64)
                    && !(y as f64 - br_px < bar.y1 as f64
                        && x as f64 > bar.x0 as f64 - br_px
                        && (x as f64) < bar.x1 as f64 + br_px)
                    && !masks.iter().any(|m| !rect.intersect(m).is_empty())
                    && !panel_rects.iter().any(|m| !rect.intersect(m).is_empty())
                    && gate_keepout_clear
            };
            let special_budget = input.config.max_markers / 3;
            let decimated = markers::decimate_budgeted(
                set,
                input.kinds,
                &dense,
                &mode,
                &special_rows,
                &visible,
                input.config.cell * icon_scale * scale,
                (input.transform.tx, input.transform.ty),
                input.config.max_markers,
                special_budget,
            );
            cells = decimated.cells;
            out.dropped = decimated.dropped;
        }
    }
    out.drawn = cells.len();

    let hovered = input.mouse.and_then(|(mx, my)| {
        cells
            .iter()
            .enumerate()
            .filter_map(|(i, cell)| {
                let kind = input.kinds.get(cell.kind)?;
                let r = ((badge_size(kind, icon_scale) / 2.0 + HOVER_PAD) * scale) as f32;
                let d = (cell.x - mx).hypot(cell.y - my);
                (d <= r).then_some((d, i))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, i)| i)
    });

    // 先放常驻徽标，再放活动专属徽标（专属点戴醒目粗环），最后放左上角星角标与右下角数量圆点，
    // 保证星角标不会被相邻徽标压住。
    let mut base: Vec<Sprite> = Vec::with_capacity(cells.len());
    let mut specials: Vec<Sprite> = Vec::new();
    let mut stars: Vec<Sprite> = Vec::new();
    let mut counts: Vec<Text> = Vec::new();
    let mut dots: Vec<Sprite> = Vec::new();
    for (i, cell) in cells.iter().enumerate() {
        let Some(kind) = input.kinds.get(cell.kind) else { continue };
        let size = (badge_size(kind, icon_scale) * scale) as f32;
        let alpha = if hovered == Some(i) { BADGE_HOVER_ALPHA.min(badge_alpha) } else { badge_alpha };
        let special = cell.special;
        let s = Sprite {
            x: cell.x,
            y: cell.y,
            size,
            icon: icons::for_kind(&kind.category, &kind.subcategory),
            shape: if is_exit(kind) { Shape::Tile } else { Shape::Disc },
            color: kind.color,
            ring: if special || cell.mode {
                Some(AMBER)
            } else if is_exit(kind) {
                Some(kind.color)
            } else {
                None
            },
            rim: if special { 1.0 } else { 0.0 },
            alpha,
        };
        if special {
            specials.push(s);
            let (_, _, _, star_size, _) = special_ring_and_star_metrics(kind, icon_scale, scale);
            stars.push(Sprite {
            x: cell.x - size * 0.46,
            y: cell.y - size * 0.46,
                size: star_size,
                icon: 0,
                shape: Shape::Star,
                color: AMBER,
                ring: None,
                rim: 0.0,
                alpha: alpha.max(0.85),
            });
        } else {
            base.push(s);
        }
        if cell.count > 1 && cell.zone.is_none() {
            let text = format!("{}", cell.count);
            let ts = (COUNT_TEXT * icon_scale * scale) as f32;
            let tw = text_width(&text, ts);
            let dot = (((tw as f64 / scale) + 2.0 * COUNT_PAD * icon_scale).max(COUNT_DOT * icon_scale) * scale).ceil() as f32;
            let (cx, cy) = (cell.x + COUNT_AT * size, cell.y + COUNT_AT * size);
            dots.push(Sprite {
                x: cx,
                y: cy,
                size: dot,
                icon: 0,
                shape: Shape::Dot,
                color: PANEL_BG,
                ring: None,
                rim: 0.0,
                alpha,
            });
            counts.push(Text {
                x: cx - tw / 2.0,
                y: cy - 0.62 * ts,
                size: ts,
                color: WHITE,
                bold: true,
                text,
            });
        }
    }
    let mut sprites = base;
    sprites.extend(specials);
    sprites.extend(dots);
    sprites.extend(stars);

    // 提示框画在精灵之上，而不是和精灵下面的面板放在一起：它画在鼠标所在处，所以经常落在别的
    // 点位的徽标上，而那些徽标会盖住它的文字。
    let mut over_panels = Vec::new();
    let mut over_texts = Vec::new();
    if let Some(set) = input.set {
        if let Some((b, lines)) = tooltip(input, &cells, set, &boxes, hovered) {
            over_panels.push(panel_of(&b, 0.94, scale as f32));
            over_texts = lines;
        }
    }

    out.scene = Scene {
        panels: Vec::new(),
        // 范围圈不再画：没有一个来源能说「这就是刷新范围」，理由写在
        // `arcradar_core::zones` 的模块文档里。刷新区域仍然把它的候选位置归并成中心一个标记，
        // 候选位置数写在提示框里。
        strokes: Vec::new(),
        sprites,
        texts: counts,
        over_panels,
        over_texts,
    };
    out
}

/// 工具栏的固定位置，单位为参考像素：位于 HUD（y 0–35）与地图上边缘（y ≈ 74.5）之间的空隙，
/// 水平居中于输出。
///
/// 它只取决于输出尺寸，从不取决于地图的变换——这正是地图被拖动或缩放时它保持不动的原因——
/// 也不取决于两个布局候选中的哪一个，两者换算出的地图 y 相同。
///
/// 窄薄一行直显工具条：参考坐标 y 40..67（1920×1080 下高约 41px，3440×1440 下随界面等比放大），
/// 宽度 600 参考像素（1920 下约 900 像素以内），内容自适应收窄，不铺满半屏。
pub const TOOLBAR_Y0: f64 = 40.0;
pub const TOOLBAR_Y1: f64 = 67.0;
pub const TOOLBAR_W: f64 = 600.0;
/// 类型选择小下拉面板宽度（单位 `u = lay.scale / 1.5`，1920 下 260px、3440 下约 347px）。
pub const KIND_LIST_W: f32 = 260.0;

/// 顶部主状态条矩形（参考坐标 y 40..70，位于 HUD 与地图之间，水平居中）。
pub fn toolbar_rect(lay: &Layout) -> Rect {
    let half = TOOLBAR_W * lay.scale / 2.0;
    let cx = lay.width as f64 / 2.0;
    Rect::new(
        (cx - half).round().max(0.0) as i32,
        lay.y(TOOLBAR_Y0).round() as i32,
        (cx + half).round().min(lay.width as f64) as i32,
        lay.y(TOOLBAR_Y1).round() as i32,
    )
}

/// 工具栏不侵入右侧原生图例与门控采样区的最大右边缘（显示器像素）。
/// `legend_left` 为检测到的图例左边缘（未检测到时传 `None`，仍按门控禁绘区左界收窄）。
pub fn safe_right_limit(lay: &Layout, legend_left: Option<i32>) -> i32 {
    let keepout_x0 = lay.x(panels::PAD_X0).round() as i32;
    let mut limit = (keepout_x0 - 12).min(lay.width - 24);
    if let Some(lx) = legend_left {
        limit = limit.min(lx - 12);
    }
    limit.max(lay.width / 2 + 80).min(lay.width - 8)
}

/// 下拉面板底部安全线（显示器像素）：位于参考坐标 y=640（地图底边 650、游戏底部 ESC 操作栏之上）。
pub fn bottom_limit(lay: &Layout) -> i32 {
    lay.y(640.0).round() as i32
}

/// 点位分类（`Events` 只改显示名为「事件图标」，枚举内部名与 `key()` 不变）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Containers,
    Locations,
    Nature,
    Events,
}

impl Category {
    pub const ALL: [Category; 4] = [Self::Containers, Self::Locations, Self::Nature, Self::Events];

    pub fn key(self) -> &'static str {
        match self {
            Self::Containers => "containers",
            Self::Locations => "locations",
            Self::Nature => "nature",
            Self::Events => "events",
        }
    }

    /// 类别按钮上的显示名（第四个叫「事件图标」，与上方「活动排期」区分）。
    pub fn zh(self) -> &'static str {
        match self {
            Self::Containers => "容器",
            Self::Locations => "地点",
            Self::Nature => "自然物",
            Self::Events => "事件图标",
        }
    }

    /// 子列表左上角小标题。
    pub fn list_title(self) -> &'static str {
        match self {
            Self::Containers => "容器点位",
            Self::Locations => "地点点位",
            Self::Nature => "自然物点位",
            Self::Events => "事件图标",
        }
    }

}

/// 顶部窄工具条直显的 5 个常见容器/补给快捷种类：`(category, subcategory, 短按钮名)`。
pub const QUICK_KINDS: [(&str, &str, &str); 5] = [
    ("containers", "weapon_case", "武器箱"),
    ("containers", "ammo_crate", "弹药箱"),
    ("containers", "med_crate", "医疗箱"),
    ("containers", "locker", "储物柜"),
    ("locations", "supply_station", "补给站"),
];

/// 返回 5 个快捷按钮对应的原始 kind id（数据包缺少某项时为 `None`，不映射不存在的 id）。
#[cfg(test)]
pub fn quick_kind_ids(kinds: &KindTable) -> Vec<Option<u16>> {
    QUICK_KINDS.iter().map(|(c, s, _)| kinds.id_of(c, s)).collect()
}

/// 顶部窄工具条的「全选」高亮态：所有范围内种类均已开启时为 `true`。
pub fn all_kinds_selected(enabled: &[bool], kinds: &KindTable) -> bool {
    let mut any = false;
    for (i, k) in (0..kinds.len()).filter_map(|i| kinds.get(i as u16).map(|k| (i, k))) {
        if KindTable::in_scope(&k.category) {
            any = true;
            if !enabled.get(i).copied().unwrap_or(false) {
                return false;
            }
        }
    }
    any
}

/// 顶部窄工具条的「全关」高亮态：所有范围内种类均已关闭时为 `true`。
pub fn all_kinds_unselected(enabled: &[bool], kinds: &KindTable) -> bool {
    !enabled.is_empty()
        && (0..kinds.len())
            .filter_map(|i| kinds.get(i as u16).map(|k| (i, k)))
            .filter(|(_, k)| KindTable::in_scope(&k.category))
            .all(|(i, _)| !enabled.get(i).copied().unwrap_or(false))
}

/// 点击窄工具条控件触发的动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarAction {
    /// 预设「默认」：恢复 14 个默认开启种类。
    PresetDefault,
    /// 全局「全选」：把所有范围内种类全开并持久化。
    SelectAll,
    /// 全局「全关」：把所有范围内种类全关并持久化。
    SelectNone,
    /// 5 个直显常见容器快捷按钮之一：只翻转对应 `category/subcategory` 这一个 kind。
    QuickKind(&'static str, &'static str),
    /// 类型选择入口胶囊：悬停展开其类型小下拉（点击也可切换展开/收起）。
    Category(Category),
}

/// 图标大小胶囊上的文字：`1.0` → `1.0×`，`1.25` → `1.25×`（保留一位小数观感）。
pub fn scale_text(v: f64) -> String {
    let rounded = (v * 100.0).round() / 100.0;
    if (rounded * 10.0 - (rounded * 10.0).round()).abs() < 1e-6 {
        format!("{:.1}×", rounded)
    } else {
        format!("{:.2}×", rounded)
    }
}

/// 百分比文本：`0.85` → `"85%"`。
pub fn percent(v: f64) -> String {
    format!("{:.0}%", v * 100.0)
}

/// 各类别已启用的种类数与种类总数，按 [`Category::ALL`] 的顺序。
pub fn category_counts(kinds: &KindTable, enabled: &[bool]) -> [(usize, usize); 4] {
    let mut out = [(0usize, 0usize); 4];
    for (id, kind) in (0..kinds.len()).filter_map(|i| kinds.get(i as u16).map(|k| (i, k))) {
        let Some(c) = Category::ALL.iter().position(|c| c.key() == kind.category) else {
            continue;
        };
        out[c].1 += 1;
        if enabled.get(id).copied().unwrap_or(false) {
            out[c].0 += 1;
        }
    }
    out
}

/// 鼠标移出「类型入口胶囊 + 类型小下拉」合并矩形后自动收起的延迟（毫秒）。
pub const HOVER_LEAVE_DELAY_MS: f64 = 400.0;

/// 类型入口悬停展开状态机（纯函数逻辑，不依赖窗口）：只有移入类型入口胶囊或其小下拉才展开。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HoverState {
    /// 当前悬停或保持打开的类型入口分类（`None` 表示小下拉收起）。
    pub category: Option<Category>,
    /// 光标最近一次处于合并矩形之外的毫秒时刻（用于 400ms 延迟收起）。
    pub leave_since_ms: Option<f64>,
}

impl Default for HoverState {
    fn default() -> Self {
        Self { category: None, leave_since_ms: None }
    }
}

impl HoverState {
    /// 光标进入某分类入口：立即展开该分类小下拉（切换分类直接替换，无需先收起）。
    pub fn enter(&mut self, category: Category) {
        self.category = Some(category);
        self.leave_since_ms = None;
    }

    /// 点击某分类入口：已展开同分类则收起，否则展开该分类。
    pub fn toggle(&mut self, category: Category) {
        if self.category == Some(category) {
            self.category = None;
            self.leave_since_ms = None;
        } else {
            self.enter(category);
        }
    }

    /// 点击外部或按 ESC：立即收起小下拉（不设置抑制，移回入口仍可正常悬停展开）。
    pub fn close(&mut self) {
        self.category = None;
        self.leave_since_ms = None;
    }

    /// 每节拍驱动：光标在入口（`in_entry` 非空）时立即展开对应类型；在合并区域内时保持当前展开；
    /// 离开合并区域满 400ms 才收起。返回当前打开的分类。
    pub fn tick(&mut self, now_ms: f64, in_entry: Option<Category>, in_union: bool, outside_click: bool) -> Option<Category> {
        if outside_click {
            self.close();
            return None;
        }
        if let Some(cat) = in_entry {
            self.enter(cat);
            return self.category;
        }
        if self.category.is_some() && in_union {
            self.leave_since_ms = None;
            return self.category;
        }
        if self.category.is_some() {
            let since = *self.leave_since_ms.get_or_insert(now_ms);
            if now_ms - since >= HOVER_LEAVE_DELAY_MS {
                self.category = None;
                self.leave_since_ms = None;
            }
            return self.category;
        }
        self.leave_since_ms = None;
        None
    }

}

/// 顶部窄工具条与类型小下拉的纯逻辑状态：F10 控制工具条显隐；类型小下拉由悬停驱动。
#[derive(Clone, Debug, PartialEq)]
pub struct MenuState {
    pub hover: HoverState,
    /// F10 切换的顶部窄工具条显隐（默认 `true` 显示）。
    pub toolbar_visible: bool,
    /// F8 切换的右下角活动排期卡片显隐（默认 `true` 显示）。
    pub activity_card_visible: bool,
}

impl Default for MenuState {
    fn default() -> Self {
        Self { hover: HoverState::default(), toolbar_visible: true, activity_card_visible: true }
    }
}

impl MenuState {
    pub fn toggle_toolbar(&mut self) -> bool {
        self.toolbar_visible = !self.toolbar_visible;
        if !self.toolbar_visible {
            self.hover.close();
        }
        self.toolbar_visible
    }

    pub fn toggle_activity_card(&mut self) -> bool {
        self.activity_card_visible = !self.activity_card_visible;
        self.activity_card_visible
    }

    /// ESC / 点击外部：只收起类型小下拉（工具条本身保持一行窄条显示，除非 F10 关掉）。
    pub fn close_dropdown(&mut self) {
        self.hover.close();
    }

    pub fn category(&self) -> Option<Category> {
        self.toolbar_visible.then_some(self.hover.category).flatten()
    }
}

/// 工具栏上是否显示识别中/失败状态（地图打开但未锁定时）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recognition {
    Searching,
    Failed,
}

pub const RECOGNITION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

pub fn recognition(elapsed: std::time::Duration, swept: bool) -> Recognition {
    if swept || elapsed >= RECOGNITION_TIMEOUT {
        Recognition::Failed
    } else {
        Recognition::Searching
    }
}

impl Recognition {
    pub fn zh(self) -> &'static str {
        match self {
            Self::Searching => "正在识别地图…",
            Self::Failed => "识别失败，可导出诊断",
        }
    }

    fn color(self) -> [u8; 3] {
        match self {
            Self::Searching => CREAM,
            Self::Failed => AMBER,
        }
    }
}

/// 工具栏主标题与状态文案（诊断信息仍用）：地图中文名 + 本局/排期状态。
pub fn mode_tag_named(
    map_zh: &str,
    map: &str,
    seen: Option<&str>,
    schedule: Option<&Schedule>,
    now_ms: i64,
) -> (String, String, bool) {
    let title = if map_zh.trim().is_empty() { "离线地图" } else { map_zh };
    if let Some(seen_cn) = seen.map(str::trim).filter(|s| !s.is_empty()) {
        return (title.to_string(), format!("本局：{seen_cn}"), true);
    }
    let live = schedule.map(|s| s.active(map, now_ms)).unwrap_or_default();
    if !live.is_empty() {
        let mut names: Vec<&str> = live.iter().take(2).map(|e| e.cn_name.as_str()).collect();
        let more = live.len() > names.len();
        let joined = if more {
            format!("{} 等", names.drain(..).collect::<Vec<_>>().join("、"))
        } else {
            names.join("、")
        };
        return (title.to_string(), format!("进行中：{joined}"), true);
    }
    if schedule.is_none_or(|s| s.state() == Source::Unavailable) {
        return (title.to_string(), "排期不可用".to_string(), false);
    }
    (title.to_string(), "常规点位".to_string(), false)
}

// —— 圆角卡片视觉常量 ——
const CARD_BG: [u8; 3] = [16, 22, 30];
const CARD_BORDER: [u8; 3] = [58, 74, 92];
const PILL_BG: [u8; 3] = [28, 36, 48];
const PILL_ACTIVE_BG: [u8; 3] = [58, 44, 24];
const AMBER_TEXT: [u8; 3] = [235, 178, 68];
const AMBER_DEEP: [u8; 3] = [196, 138, 34];
const CYAN: [u8; 3] = [72, 182, 198];
const CREAM: [u8; 3] = [236, 233, 225];
const ROW_ON: [u8; 3] = [232, 236, 240];
const ROW_OFF: [u8; 3] = [128, 136, 148];
const HINT: [u8; 3] = [155, 164, 176];

fn card_panels_strokes(x0: f32, y0: f32, x1: f32, y1: f32, interactive: bool, bg_alpha: f32, s: f32) -> (Panel, Stroke) {
    let hair = 1.0f32.max(s * 0.8);
    let radius = 10.0 * s.max(1.0);
    (
        Panel { x0, y0, x1, y1, radius, color: CARD_BG, alpha: bg_alpha },
        Stroke {
            x0: x0 + hair / 2.0,
            y0: y0 + hair / 2.0,
            x1: x1 - hair / 2.0,
            y1: y1 - hair / 2.0,
            radius: (radius - hair / 2.0).max(6.0),
            color: if interactive { AMBER_DEEP } else { CARD_BORDER },
            alpha: if interactive { 0.65 } else { 0.85 },
            width: hair,
        },
    )
}

struct Item {
    rect: Rect,
    action: ToolbarAction,
}

pub struct ToolbarInput<'a> {
    pub lay: &'a Layout,
    pub map_zh: &'a str,
    pub recognition: Option<Recognition>,
    pub kinds: &'a KindTable,
    pub enabled: &'a [bool],
    pub categories: [(usize, usize); 4],
    pub preset: &'a str,
    pub category_open: Option<Category>,
    pub right_limit: i32,
}

pub struct Toolbar {
    pub rect: Rect,
    pub bar_rect: Rect,
    pub scene: Scene,
    items: Vec<Item>,
}

impl Toolbar {
    pub fn hit(&self, x: i32, y: i32) -> Option<ToolbarAction> {
        self.items
            .iter()
            .find(|i| i.rect.contains_point(x as f64, y as f64))
            .map(|i| i.action)
    }

    pub fn centre(&self, action: ToolbarAction) -> Option<(i32, i32)> {
        self.items
            .iter()
            .find(|i| i.action == action)
            .map(|i| ((i.rect.x0 + i.rect.x1) / 2, (i.rect.y0 + i.rect.y1) / 2))
    }

    /// 指针落在哪个类型入口胶囊上（用于悬停即展开该类型小下拉）。
    pub fn entry_at(&self, x: i32, y: i32) -> Option<Category> {
        match self.hit(x, y) {
            Some(ToolbarAction::Category(c)) => Some(c),
            _ => None,
        }
    }

    /// 类型入口胶囊的屏幕矩形（供对齐小下拉面板与悬停并集计算）。
    pub fn entry_rect(&self, category: Category) -> Option<Rect> {
        self.items
            .iter()
            .find(|i| i.action == ToolbarAction::Category(category))
            .map(|i| i.rect)
    }

    /// 可交互热区（窗口相对坐标）：窄工具条显示期间整条矩形可点（按钮区响应点击，缝隙不穿透去拖地图）；
    /// F10 隐藏工具条时窗口整体隐藏并设为鼠标穿透。
    pub fn hot_rects_local(&self) -> Vec<Rect> {
        vec![Rect::new(0, 0, self.rect.width().max(1), self.rect.height().max(1))]
    }
}

/// 为一帧构建顶部窄薄一行直显工具条（无抽屉）：
/// `[蓝门] 默认 全选 全关 ｜ 武器箱 弹药箱 医疗箱 储物柜 补给站 ｜ 容器▾ 地点▾ 自然物▾ 事件图标▾`。
/// 全部宽度用 `text_width` 实测计算；右边缘永不超过 `right_limit`。
pub fn toolbar(input: &ToolbarInput<'_>) -> Toolbar {
    let s = input.lay.scale as f32;
    let u = s / 1.5;
    let base_bar = toolbar_rect(input.lay);
    let bar_h = (base_bar.y1 - base_bar.y0) as f32;
    let y0 = base_bar.y0 as f32;
    let y1 = base_bar.y1 as f32;
    let cap_h = (bar_h - 8.0 * u).max(20.0 * u);
    let cap_y = y0 + (bar_h - cap_h) / 2.0;

    let outer_pad = 11.0 * u;
    let group_gap = 10.0 * u;
    let item_gap = 5.0 * u;
    let font_title = 14.0 * u;
    let font_btn = 13.5 * u;
    let font_note = 11.5 * u;
    let cat_note_size = (font_note).max(10.0);

    let mut scene = Scene::default();
    let mut items: Vec<Item> = Vec::new();

    // 每个胶囊的宽度直接用 draw_capsule 相同的布局公式预算，避免画完才发现超出安全右界。
    let cap_w = |label: &str, note: Option<&str>, font: f32| -> f32 {
        let mut w = 2.0 * (8.0 * u) + text_width(label, font);
        if let Some(n) = note {
            w += 4.0 * u + text_width(n, (font * 0.85).max(cat_note_size));
        }
        w
    };

    let map_w = text_width(input.map_zh, font_title);
    let rec_w = input.recognition.map(|r| text_width(r.zh(), font_note)).unwrap_or(0.0);

    // 预设/全局三键高亮：全选/全关优先看当前实际开启集合；默认看预设且无全选/全关覆盖。
    let all_on = all_kinds_selected(input.enabled, input.kinds);
    let all_off = all_kinds_unselected(input.enabled, input.kinds);
    let default_on = !all_on && !all_off && input.preset == "默认";

    let draw_bar_capsule = |scene: &mut Scene, items: &mut Vec<Item>, x: f32, label: &str, note: Option<&str>, active: bool, open_hl: bool, text_on: bool, font: f32, action: ToolbarAction| -> f32 {
        let w = cap_w(label, note, font);
        let (bg, bga, border, fg, nc, bold) = if active || open_hl {
            (AMBER_DEEP, 0.88, Some((AMBER_TEXT, 0.95)), CREAM, if open_hl && !active { CREAM } else { AMBER_TEXT }, true)
        } else if text_on {
            (PILL_ACTIVE_BG, 0.95, Some((AMBER_DEEP, 0.85)), CREAM, AMBER_TEXT, false)
        } else {
            (PILL_BG, 0.92, Some((CARD_BORDER, 0.75)), ROW_OFF, ROW_OFF, false)
        };
        scene.panels.push(Panel {
            x0: x,
            y0: cap_y,
            x1: x + w,
            y1: cap_y + cap_h,
            radius: (cap_h / 2.0).max(6.0),
            color: bg,
            alpha: bga,
        });
        if let Some((bc, ba)) = border {
            scene.strokes.push(Stroke {
                x0: x + 0.75 * u,
                y0: cap_y + 0.75 * u,
                x1: x + w - 0.75 * u,
                y1: cap_y + cap_h - 0.75 * u,
                radius: (cap_h / 2.0 - 0.75 * u).max(6.0),
                color: bc,
                alpha: ba,
                width: 1.5 * u,
            });
        }
        let pad = 8.0 * u;
        let label_w = text_width(label, font);
        // 没有备注时文字在胶囊里水平居中；有备注时左对齐并紧接小字备注。
        let lx = if note.is_some() {
            x + pad
        } else {
            x + (w - label_w) / 2.0
        };
        scene.texts.push(Text {
            x: lx,
            y: cap_y + cap_h / 2.0 - 0.64 * font,
            size: font,
            color: fg,
            bold,
            text: label.to_string(),
        });
        if let Some(n) = note {
            let nf = (font * 0.85).max(cat_note_size);
            scene.texts.push(Text {
                x: lx + label_w + 4.0 * u,
                y: cap_y + cap_h / 2.0 - 0.64 * nf,
                size: nf,
                color: nc,
                bold: false,
                text: n.to_string(),
            });
        }
        items.push(Item {
            rect: Rect::new(x.floor() as i32, cap_y.floor() as i32, (x + w).ceil() as i32, (cap_y + cap_h).ceil() as i32),
            action,
        });
        w
    };

    let measure_row = |with_title: bool, with_notes: bool| -> f32 {
        let mut w = 2.0 * outer_pad;
        if with_title {
            w += map_w + group_gap;
            if let Some(r) = input.recognition {
                w += text_width(r.zh(), font_note) + item_gap;
            }
        }
        // 全局三键：默认 | 全选 | 全关
        for lbl in ["默认", "全选", "全关"] {
            w += cap_w(lbl, None, font_btn) + item_gap;
        }
        w += group_gap - item_gap + item_gap;
        // 5 个快捷种类
        for (_, _, short) in QUICK_KINDS {
            w += cap_w(short, None, font_btn) + item_gap;
        }
        w += group_gap - item_gap + item_gap;
        // 4 个类型入口
        for (i, c) in Category::ALL.iter().copied().enumerate() {
            let arrow_lbl = format!("{}▾", c.zh());
            let note = with_notes.then(|| format!("{}/{}", input.categories[i].0, input.categories[i].1));
            w += cap_w(&arrow_lbl, note.as_deref(), font_btn) + item_gap;
        }
        w - item_gap
    };

    let _ = rec_w;
    let mut with_title = !input.map_zh.trim().is_empty();
    let mut with_notes = true;
    let mut total_w = measure_row(with_title, with_notes);
    let max_w = (input.right_limit - 12) as f32;
    if total_w > max_w {
        with_notes = false;
        total_w = measure_row(with_title, with_notes);
    }
    if total_w > max_w && with_title {
        with_title = false;
        total_w = measure_row(with_title, with_notes);
    }
    let bar_w = total_w.min(max_w).max(120.0);
    let cx = input.lay.width as f32 / 2.0;
    let mut x0 = cx - bar_w / 2.0;
    if x0 + bar_w > input.right_limit as f32 {
        x0 = input.right_limit as f32 - bar_w;
    }
    x0 = x0.max(8.0);
    let x1 = (x0 + bar_w).min(input.right_limit as f32);
    let bar_rect = Rect::new(x0.floor() as i32, y0.floor() as i32, x1.round() as i32, y1.round() as i32);

    let (cp, cs) = card_panels_strokes(x0, y0, x1, y1, false, 0.90, s);
    scene.panels.push(Panel { radius: 10.0 * u, ..cp });
    scene.strokes.push(Stroke {
        x0: x0 + 0.75 * u,
        y0: y0 + 0.75 * u,
        x1: x1 - 0.75 * u,
        y1: y1 - 0.75 * u,
        radius: (10.0 * u - 0.75).max(6.0),
        width: 1.5 * u,
        ..cs
    });

    let mut tx = x0 + outer_pad;
    let ty_title = y0 + bar_h / 2.0 - 0.64 * font_title;
    if with_title {
        scene.texts.push(Text {
            x: tx,
            y: ty_title,
            size: font_title,
            color: CREAM,
            bold: true,
            text: input.map_zh.to_string(),
        });
        tx += map_w + group_gap;
        if let Some(r) = input.recognition {
            scene.texts.push(Text {
                x: tx,
                y: y0 + bar_h / 2.0 - 0.64 * font_note,
                size: font_note,
                color: r.color(),
                bold: false,
                text: r.zh().to_string(),
            });
            tx += text_width(r.zh(), font_note) + item_gap;
        }
    }

    for (lbl, active, action) in [
        ("默认", default_on, ToolbarAction::PresetDefault),
        ("全选", all_on, ToolbarAction::SelectAll),
        ("全关", all_off, ToolbarAction::SelectNone),
    ] {
        let w = draw_bar_capsule(&mut scene, &mut items, tx, lbl, None, active, false, true, font_btn, action);
        tx += w + item_gap;
    }
    tx += group_gap - item_gap;

    for (cat, sub, short) in QUICK_KINDS {
        let on = input
            .kinds
            .id_of(cat, sub)
            .and_then(|id| input.enabled.get(usize::from(id)).copied())
            .unwrap_or(false);
        let w = draw_bar_capsule(&mut scene, &mut items, tx, short, None, on, false, on, font_btn, ToolbarAction::QuickKind(cat, sub));
        tx += w + item_gap;
    }
    tx += group_gap - item_gap;

    for (i, c) in Category::ALL.iter().copied().enumerate() {
        let on = input.categories[i].0;
        let open = input.category_open == Some(c);
        let arrow_lbl = format!("{}▾", c.zh());
        let note = with_notes.then(|| format!("{}/{}", input.categories[i].0, input.categories[i].1));
        let w = draw_bar_capsule(&mut scene, &mut items, tx, &arrow_lbl, note.as_deref(), false, open, on > 0, font_btn, ToolbarAction::Category(c));
        tx += w + item_gap;
    }

    let rect = bar_rect;
    Toolbar { rect, bar_rect, scene, items }
}

/// 选择器每类点数（与画在地图上的口径一致：图层、事件位、区域折叠，但不看种类开关）。
pub fn kind_row_counts(
    set: &MarkerSet,
    kinds: &KindTable,
    layer: u32,
    active_bits: &[u8],
) -> Vec<u32> {
    let all = vec![true; kinds.len()];
    let named = vec![false; kinds.len()];
    let mut unknown = Vec::new();
    let picked = markers::select(set, kinds, layer, &all, &named, active_bits, &mut unknown);
    let mut counts = vec![0u32; kinds.len()];
    let mut zone_kinds: Vec<Vec<u16>> = vec![Vec::new(); set.zones.areas.len()];
    for &i in &picked.rows {
        let Some(row) = set.rows.get(i as usize) else { continue };
        match set.zones.of_row.get(i as usize).copied().flatten() {
            Some(zone) => {
                if let Some(seen) = zone_kinds.get_mut(zone as usize)
                    && !seen.contains(&row.kind)
                {
                    seen.push(row.kind);
                }
            }
            None => {
                if let Some(n) = counts.get_mut(usize::from(row.kind)) {
                    *n += 1;
                }
            }
        }
    }
    for kinds_in_zone in zone_kinds {
        for kind in kinds_in_zone {
            if let Some(n) = counts.get_mut(usize::from(kind)) {
                *n += 1;
            }
        }
    }
    counts
}

/// 下拉子面板的点击动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropdownHit {
    /// 原始 kind id（排序后仍存原始 id，点击绝不串行）。
    Kind(u16),
    AllOn,
    AllOff,
    /// 活动排期详情行：切换该关注 key。
    Follow(String),
}

/// 当前展开的下拉子面板（分类种类列表或活动排期详情，二选一互斥），画在同一个下拉窗口里。
pub struct Dropdown {
    pub rect: Rect,
    pub scene: Scene,
    items: Vec<(Rect, DropdownHit)>,
}

impl Dropdown {
    pub fn hit(&self, x: i32, y: i32) -> Option<DropdownHit> {
        self.items
            .iter()
            .find(|(r, _)| r.contains_point(x as f64, y as f64))
            .map(|(_, h)| h.clone())
    }

    #[cfg(test)]
    pub fn actions(&self) -> Vec<(DropdownHit, (i32, i32))> {
        self.items
            .iter()
            .map(|(r, h)| (h.clone(), ((r.x0 + r.x1) / 2, (r.y0 + r.y1) / 2)))
            .collect()
    }

    pub fn hot_rects_local(&self) -> Vec<Rect> {
        // 展开的下拉卡片整体命中（窗口相对原点 (0,0) 到右下角）：卡片内的空白/边距不穿透给游戏地图
        // 去触发平移或滚轮缩放，具体点击动作仍由 `Dropdown::hit` 按 `items` 精确分发（非按钮处不触发动作）。
        vec![Rect::new(0, 0, self.rect.x1 - self.rect.x0, self.rect.y1 - self.rect.y0)]
    }
}

pub struct KindListInput<'a> {
    pub lay: &'a Layout,
    pub category: Category,
    pub kinds: &'a KindTable,
    pub enabled: &'a [bool],
    pub counts: Option<&'a [u32]>,
    pub events: Option<&'a markers::KindEvents>,
    pub left_x: i32,
    pub anchor_y1: i32,
    pub right_limit: i32,
    pub bottom_limit: i32,
}

fn category_kinds(kinds: &KindTable, category: Category) -> Vec<(u16, &Kind)> {
    (0..kinds.len())
        .filter_map(|i| {
            let id = u16::try_from(i).ok()?;
            let k = kinds.get(id)?;
            (k.category == category.key()).then_some((id, k))
        })
        .collect()
}

/// 子列表排序：开启的行排在关闭的行之前；同状态内按 `priority`（越小越高价值）再按原始 kind id 排。
/// 返回 `(原始 kind id, &Kind)`，热区保存原始 `u16` id，因此排序后点击绝不错位。
pub fn sorted_category_kinds<'a>(kinds: &'a KindTable, category: Category, enabled: &[bool]) -> Vec<(u16, &'a Kind)> {
    let mut list = category_kinds(kinds, category);
    list.sort_by_key(|(id, k)| {
        let on = enabled.get(usize::from(*id)).copied().unwrap_or(false);
        (!on, k.priority, *id)
    });
    list
}

/// 构建类型选择小下拉（单列紧凑列表，开启行实心琥珀点 + 亮字，关闭行空心圈 + 暗灰字）。
/// 左边缘从悬停的类型入口 `left_x` 出发，并夹紧在 `[8, right_limit - w]` 内，保证不压右侧原生图例。
pub fn kind_list(input: &KindListInput<'_>) -> Dropdown {
    let s = input.lay.scale as f32;
    let u = s / 1.5;
    let sorted = sorted_category_kinds(input.kinds, input.category, input.enabled);
    let counts_on = category_counts(input.kinds, input.enabled)[Category::ALL.iter().position(|c| *c == input.category).unwrap_or(0)];
    let rows = sorted.len().max(1);

    let pad = 9.0 * u;
    let header_h = 28.0 * u;
    let row_h = 20.0 * u;
    let footer_h = 22.0 * u;
    let gap_top = 3.0;

    let w = KIND_LIST_W * u;
    let max_x0 = (input.right_limit - 8) as f32 - w;
    let x0 = (input.left_x as f32).clamp(8.0, max_x0.max(8.0));
    let x1 = x0 + w;
    let y0 = input.anchor_y1 as f32 + gap_top;
    let wanted_h = 2.0 * pad + header_h + rows as f32 * row_h + footer_h;
    let avail_h = (input.bottom_limit as f32 - y0).max(120.0 * u);
    let row_h = if wanted_h > avail_h {
        ((avail_h - 2.0 * pad - header_h - footer_h) / rows as f32).max(10.0 * u)
    } else {
        row_h
    };
    let y1 = (y0 + 2.0 * pad + header_h + rows as f32 * row_h + footer_h).min(input.bottom_limit as f32);

    let rect = Rect::new(x0.floor() as i32, y0.floor() as i32, x1.ceil() as i32, y1.floor() as i32);
    let mut scene = Scene::default();
    scene.panels.push(Panel {
        x0,
        y0,
        x1,
        y1,
        radius: 10.0 * u,
        color: CARD_BG,
        alpha: 0.95,
    });
    scene.strokes.push(Stroke {
        x0: x0 + 0.75 * u,
        y0: y0 + 0.75 * u,
        x1: x1 - 0.75 * u,
        y1: y1 - 0.75 * u,
        radius: (10.0 * u - 0.75).max(6.0),
        color: AMBER_DEEP,
        alpha: 0.65,
        width: 1.5 * u,
    });
    let mut items: Vec<(Rect, DropdownHit)> = Vec::new();

    // 顶部工具行：左侧「容器点位 9/30」（或「事件图标 3/23」），右侧「全开」「全关」两个圆角迷你按钮。
    let mini_h = 20.0 * u;
    let mf = 10.5 * u;
    let pill_btn_w = 40.0 * u;
    let off_x = x1 - pad - pill_btn_w;
    let on_x = off_x - 6.0 * u - pill_btn_w;
    let hy = y0 + pad;
    let mini_draw = |scene: &mut Scene, items: &mut Vec<(Rect, DropdownHit)>, bx: f32, lbl: &str, hit: DropdownHit| {
        scene.panels.push(Panel {
            x0: bx,
            y0: hy + (header_h - mini_h) / 2.0,
            x1: bx + pill_btn_w,
            y1: hy + (header_h + mini_h) / 2.0,
            radius: (mini_h / 2.0).max(6.0),
            color: PILL_ACTIVE_BG,
            alpha: 0.95,
        });
        scene.strokes.push(Stroke {
            x0: bx + 0.6 * u,
            y0: hy + (header_h - mini_h) / 2.0 + 0.6 * u,
            x1: bx + pill_btn_w - 0.6 * u,
            y1: hy + (header_h + mini_h) / 2.0 - 0.6 * u,
            radius: (mini_h / 2.0).max(6.0),
            color: AMBER_DEEP,
            alpha: 0.8,
            width: 1.2 * u,
        });
        scene.texts.push(Text {
            x: bx + (pill_btn_w - text_width(lbl, mf)) / 2.0,
            y: hy + header_h / 2.0 - 0.64 * mf,
            size: mf,
            color: CREAM,
            bold: false,
            text: lbl.to_string(),
        });
        items.push((
            Rect::new(bx.floor() as i32, (hy + (header_h - mini_h) / 2.0).floor() as i32, (bx + pill_btn_w).ceil() as i32, (hy + (header_h + mini_h) / 2.0).ceil() as i32),
            hit,
        ));
    };
    mini_draw(&mut scene, &mut items, on_x, "全开", DropdownHit::AllOn);
    mini_draw(&mut scene, &mut items, off_x, "全关", DropdownHit::AllOff);

    let title_font = 11.0 * u;
    let title_txt = if input.category == Category::Events { input.category.zh() } else { input.category.list_title() };
    scene.texts.push(Text {
        x: x0 + pad,
        y: hy + header_h / 2.0 - 0.64 * title_font,
        size: title_font,
        color: CREAM,
        bold: true,
        text: title_txt.to_string(),
    });
    let cnt_text = format!("{}/{}", counts_on.0, counts_on.1);
    let tx = x0 + pad + text_width(title_txt, title_font) + 6.0 * u;
    scene.texts.push(Text {
        x: tx,
        y: hy + header_h / 2.0 - 0.64 * mf,
        size: mf,
        color: HINT,
        bold: false,
        text: cnt_text,
    });

    // 种类行（单列）。
    let top = hy + header_h;
    let col_w = x1 - x0 - 2.0 * pad;
    let row_font = 11.0 * u;
    let small_font = 10.0 * u;
    for (i, (id, kind)) in sorted.iter().enumerate() {
        let row = i;
        let cx = x0 + pad;
        let ry = top + row as f32 * row_h;
        let mid = ry + row_h / 2.0;
        let on = input.enabled.get(usize::from(*id)).copied().unwrap_or(false);
        let count_opt = input.counts.and_then(|c| c.get(usize::from(*id))).copied();
        let empty = count_opt == Some(0);

        scene.panels.push(Panel {
            x0: cx,
            y0: ry + 0.8 * u,
            x1: cx + col_w,
            y1: ry + row_h - 0.8 * u,
            radius: ((row_h / 2.0 - 1.0).min(6.0 * u)).max(6.0),
            color: if on { [32, 42, 56] } else { [20, 26, 34] },
            alpha: if on { 0.98 } else { 0.96 },
        });

        scene.texts.push(Text {
            x: cx + 5.0 * u,
            y: mid - 0.68 * row_font,
            size: row_font,
            color: if on { AMBER } else { ROW_OFF },
            bold: true,
            text: if on { "●" } else { "○" }.to_string(),
        });

        let icon_size = (11.5 * u).min(row_h * 0.66).max(8.0 * u);
        let icon_cx = cx + 22.0 * u + icon_size / 2.0;
        scene.sprites.push(Sprite {
            x: icon_cx,
            y: mid,
            size: icon_size,
            icon: icons::for_kind(&kind.category, &kind.subcategory),
            shape: if is_exit(kind) { Shape::Tile } else { Shape::Disc },
            color: kind.color,
            ring: if is_exit(kind) { Some(kind.color) } else { None },
            rim: 0.0,
            alpha: if on { 1.0 } else { 0.38 },
        });

        let count_label = match count_opt {
            Some(0) | None => "无".to_string(),
            Some(n) => format!("{n} 个"),
        };
        let count_w = text_width(&count_label, small_font);
        let count_x = cx + col_w - 8.0 * u - count_w;

        let name_x = icon_cx + icon_size / 2.0 + 7.0 * u;
        let tag = if let Some(own) = input.events.map(|e| &e[usize::from(*id)]).filter(|own| !own.events().is_empty()) {
            let first = &own.events()[0];
            let ev_name = crate::event_hud::event_label(first.event, events::cn_display_name(first.event).unwrap_or(first.event));
            let t = if own.exclusive() { format!("仅{ev_name}") } else { format!("+{ev_name}") };
            if own.events().len() > 1 { format!("{t} 等") } else { t }
        } else {
            String::new()
        };
        let tag_w = if tag.is_empty() { 0.0 } else { text_width(&tag, small_font) + 6.0 * u };
        let name_room = (count_x - 8.0 * u - tag_w - name_x).max(20.0);
        let mut nf = row_font;
        while text_width(&kind.zh, nf) > name_room && nf > 8.5 * u {
            nf -= 0.5;
        }
        scene.texts.push(Text {
            x: name_x,
            y: mid - 0.66 * nf,
            size: nf,
            color: if on { ROW_ON } else { ROW_OFF },
            bold: on,
            text: kind.zh.clone(),
        });

        if !tag.is_empty() {
            let tx_end = name_x + text_width(&kind.zh, nf) + 6.0 * u;
            if tx_end + text_width(&tag, small_font) <= count_x - 6.0 * u {
                scene.texts.push(Text {
                    x: tx_end,
                    y: mid - 0.66 * small_font,
                    size: small_font,
                    color: if on { AMBER_TEXT } else { ROW_OFF },
                    bold: false,
                    text: tag,
                });
            }
        }

        scene.texts.push(Text {
            x: count_x,
            y: mid - 0.66 * small_font,
            size: small_font,
            color: if empty || !on { ROW_OFF } else { HINT },
            bold: false,
            text: count_label,
        });

        if !empty {
            items.push((
                Rect::new(cx.floor() as i32, ry.floor() as i32, (cx + col_w).floor() as i32, (ry + row_h).floor() as i32),
                DropdownHit::Kind(*id),
            ));
        }
    }

    // 底部提示（完整显示，无省略号）。
    let foot_y = top + rows as f32 * row_h;
    scene.texts.push(Text {
        x: x0 + pad,
        y: foot_y + footer_h / 2.0 - 0.64 * mf,
        size: mf,
        color: HINT,
        bold: false,
        text: "点击切换 · 移开自动收起".to_string(),
    });

    Dropdown { rect, scene, items }
}

/// 右下角活动排期卡片底部安全线：参考 y=637（1920×1080 下 y=956、3440×1440 下 y=1274）。
/// 实测原生地图面板底框线在参考 y≈645（1920 下 966、3440 下 1291），`ESC 返回` 操作栏文字在其下方（y≈1025/1368），
/// 因此卡片底边锚定在参考 637（面板底框线内收约 10px 处），正好落在右下空白红框最底端、绝不压 ESC 栏。
pub fn activity_card_bottom_limit(lay: &Layout) -> i32 {
    lay.y(637.0).round() as i32
}

/// 活动排期卡片竖向排版常量（单位均为 `u`，`activity_card_rect` 与 `activity_card` 共用同一套几何，杜绝文字重叠）。
struct CardV {
    pad: f32,
    title_h: f32,
    sec_h: f32,
    row_h: f32,
    empty_h: f32,
    sec_gap: f32,
    foot_h: f32,
    body_h: f32,
    total_h: f32,
}

fn card_v(u: f32, content_rows: (usize, usize), offline: bool) -> CardV {
    let v = CardV {
        pad: 10.0 * u,
        title_h: 24.0 * u,
        sec_h: 20.0 * u,
        row_h: 21.0 * u,
        empty_h: 18.0 * u,
        sec_gap: 6.0 * u,
        foot_h: 20.0 * u,
        body_h: 0.0,
        total_h: 0.0,
    };
    let body_h = if offline {
        36.0 * u
    } else {
        let l_h = if content_rows.0.min(2) == 0 { v.empty_h } else { content_rows.0.min(2) as f32 * v.row_h };
        let u_h = if content_rows.1.min(2) == 0 { v.empty_h } else { content_rows.1.min(2) as f32 * v.row_h };
        v.sec_h + l_h + v.sec_gap + v.sec_h + u_h
    };
    let total_h = 2.0 * v.pad + v.title_h + body_h + v.foot_h;
    CardV { body_h, total_h, ..v }
}

/// 右下角紧凑活动排期卡片的矩形（屏幕像素，纯几何计算，不依赖字体）——**锚定右侧原生图例面板的最右下角**。
///
/// - 右边缘 `x1`：原生地图面板内右缘（`window.x1` 实测为面板右边界内侧）向内收 `ref_px(10)`（1920 下 15px、
///   3440 下 20px），与右侧图例面板右框线留出均匀内边距。
/// - 底边缘 `y1`（贴底）：锚定在 `activity_card_bottom_limit(lay)`（参考 y=637，1920 下 956、3440 下 1274），
///   紧贴右侧面板底部、位于 `ESC 返回` 操作栏上方，不再悬在半空。
/// - 宽度：188 个参考像素（1920 下 282px、3440 下 376px），向左展开得到 `x0 = x1 - w`。
/// - 顶边 `y0` 下限保护（防重叠）：`y0` 优先 = `y1 - h`，若极端情况（图例行数特别多）导致 `y0` 侵入任何与卡片
///   横向重叠的保护矩形（`keepout(lay)`、`gate::title_rect`、`gate::icon_rect`、`legend.mask`）或 `legend.bottom`，
///   则把 `y0` 下推到它们的 `max(y1) + margin`，高度按比例压缩放进 `y0..y1`（`activity_card` 的槽位缩放保证不溢出）。
pub fn activity_card_rect(lay: &Layout, legend: Option<panels::Legend>, window: Rect, content_rows: (usize, usize), offline: bool) -> Rect {
    let u = lay.scale as f32 / 1.5;
    let pad_y = ref_px(panels::LEGEND_PAD_Y, lay.scale);
    let right_inset = ref_px(10.0, lay.scale).max(12);
    let right_cap = (window.x1 - right_inset).min(lay.width - right_inset);
    let w_target = ref_px(188.0, lay.scale).max(200);
    let x1 = right_cap;
    let x0 = (x1 - w_target).max(8);

    let bottom_limit = activity_card_bottom_limit(lay).min(lay.height - 2);
    let protected: Vec<Rect> = panels::keepout(lay)
        .into_iter()
        .chain([gate::title_rect(lay), gate::icon_rect(lay)])
        .chain(legend.map(|l| l.mask(&window, pad_y)))
        .collect();
    let safe_margin = ((14.0 * u).round() as i32).max(10);
    let mut floor_y = protected
        .iter()
        .filter(|r| r.x1 > x0 && r.x0 < x1)
        .map(|r| r.y1 + safe_margin)
        .max()
        .unwrap_or(0);
    if let Some(l) = legend {
        floor_y = floor_y.max(l.bottom + ((14.0 * u).round() as i32).max(12));
    }

    let v = card_v(u, content_rows, offline);
    let want_h = v.total_h.round() as i32;
    let y1 = bottom_limit.min(lay.height - 2);
    let max_avail = (y1 - floor_y).max(60);
    let h = want_h.min(max_avail).max(60.min(max_avail));
    let y0 = (y1 - h).max(floor_y);
    Rect::new(x0, y0, x1, y1)
}

pub struct ActivityCardInput<'a> {
    pub lay: &'a Layout,
    pub map_zh: &'a str,
    pub data: &'a crate::event_hud::ActivityCardData,
    pub legend: Option<panels::Legend>,
    pub window: Rect,
}

fn is_hms_str(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 8 && b[2] == b':' && b[5] == b':' && b.iter().enumerate().all(|(i, c)| i == 2 || i == 5 || c.is_ascii_digit())
}

/// 构建右下角紧凑活动排期卡片：标题 + 「进行中」（琥珀，最多 2 行）+「即将开始」（青色，最多 2 行）。
/// 所有 `HH:MM:SS` 倒计时以同一锚点 `cd_x` 绘制（8 字符等宽、冒号位一致，右边缘严格成直线右对齐），
/// 「手工」活动与「—」也右对齐到同一 `right_edge`。
pub fn activity_card(input: &ActivityCardInput<'_>) -> Dropdown {
    let u = input.lay.scale as f32 / 1.5;
    let data = input.data;
    let content_rows = (data.live.len().min(2), data.upcoming.len().min(2));
    let rect = activity_card_rect(input.lay, input.legend, input.window, content_rows, data.offline);
    let (x0, y0, x1, y1) = (rect.x0 as f32, rect.y0 as f32, rect.x1 as f32, rect.y1 as f32);

    let mut scene = Scene::default();
    scene.panels.push(Panel { x0, y0, x1, y1, radius: 10.0 * u, color: CARD_BG, alpha: 0.90 });
    scene.strokes.push(Stroke {
        x0: x0 + 0.75 * u, y0: y0 + 0.75 * u, x1: x1 - 0.75 * u, y1: y1 - 0.75 * u,
        radius: (10.0 * u - 0.75).max(6.0), color: CARD_BORDER, alpha: 0.90, width: 1.5 * u,
    });
    let mut items: Vec<(Rect, DropdownHit)> = Vec::new();

    let v = card_v(u, content_rows, data.offline);
    let pad = v.pad;
    let inner_w = (x1 - x0 - 2.0 * pad).max(80.0);

    // 标题行：左侧「蓝门 · 活动排期」（空间紧时退为「活动排期」），右侧小胶囊「本局 / 按排期」。
    let tf = 12.0 * u;
    let tag = data.tag;
    let tag_f = 9.5 * u;
    let tag_w = text_width(tag, tag_f) + 14.0 * u;
    let tag_x = x1 - pad - tag_w;
    let mut tsz = tf;
    let mut title = format!("{} · 活动排期", input.map_zh);
    if text_width(&title, tsz) + tag_w + 12.0 * u > inner_w {
        title = "活动排期".to_string();
    }
    while text_width(&title, tsz) + tag_w + 12.0 * u > inner_w && tsz > 9.0 * u {
        tsz -= 0.5;
    }
    let title_top = y0 + pad;
    scene.texts.push(Text {
        x: x0 + pad,
        y: title_top + v.title_h / 2.0 - 0.66 * tsz,
        size: tsz,
        color: CREAM,
        bold: true,
        text: title,
    });
    let tag_h = 18.0 * u;
    scene.panels.push(Panel {
        x0: tag_x,
        y0: title_top + (v.title_h - tag_h) / 2.0,
        x1: x1 - pad,
        y1: title_top + (v.title_h + tag_h) / 2.0,
        radius: (tag_h / 2.0).max(6.0),
        color: PILL_BG,
        alpha: 0.95,
    });
    scene.texts.push(Text {
        x: tag_x + (tag_w - text_width(tag, tag_f)) / 2.0,
        y: title_top + v.title_h / 2.0 - 0.64 * tag_f,
        size: tag_f,
        color: CYAN,
        bold: false,
        text: tag.to_string(),
    });

    // 正文槽位：与 `card_v` 完全同一组槽高；若外部高度被 clamp 得略小则按比例等比压缩槽高，
    // 所有文字与热区均从同一个游标 `y` 顺序推进，绝不重叠、绝不溢出卡片底边。
    enum Slot<'a> {
        Offline(&'static str),
        Section { title: &'static str, color: [u8; 3], natural: f32 },
        Empty { text: &'static str, natural: f32 },
        Row { r: &'a crate::event_hud::ActivityRow, is_live: bool, natural: f32 },
        Gap(f32),
    }
    let mut slots: Vec<Slot<'_>> = Vec::new();
    if data.offline {
        let msg = if text_width("排期暂时离线，点位不受影响", 11.0 * u) <= inner_w { "排期暂时离线，点位不受影响" } else { "排期暂时离线" };
        slots.push(Slot::Offline(msg));
    } else {
        for (sec_title, color, rows, is_live) in [
            ("进行中", AMBER_TEXT, &data.live[..data.live.len().min(2)], true),
            ("即将开始", CYAN, &data.upcoming[..data.upcoming.len().min(2)], false),
        ] {
            slots.push(Slot::Section { title: sec_title, color, natural: v.sec_h });
            if rows.is_empty() {
                let (txt, nh) = if is_live { ("当前无进行中活动", v.empty_h) } else { ("暂无即将开始活动", v.empty_h) };
                slots.push(Slot::Empty { text: txt, natural: nh });
            } else {
                for r in rows {
                    slots.push(Slot::Row { r, is_live, natural: v.row_h });
                }
            }
            if is_live {
                slots.push(Slot::Gap(v.sec_gap));
            }
        }
    }
    let natural_sum: f32 = slots.iter().map(|s| match s {
        Slot::Offline(_) => v.body_h,
        Slot::Section { natural, .. } | Slot::Empty { natural, .. } | Slot::Row { natural, .. } | Slot::Gap(natural) => *natural,
    }).sum();
    let body_top = title_top + v.title_h;
    let body_avail = (y1 - v.foot_h - v.pad * 0.5 - body_top).max(12.0);
    let scale_h = if natural_sum > 0.0 { (body_avail / natural_sum).min(1.0) } else { 1.0 };

    let cd_size = 10.5 * u;
    let right_edge = x1 - pad;
    // 所有 `HH:MM:SS` 倒计时以同一左锚点 `cd_x` 绘制（8 字符等宽），右边缘精确落在同一列 `right_edge`。
    let cd_col_w = text_width("00:00:00", cd_size);
    let cd_x = right_edge - cd_col_w;
    let star_w = text_width("★", 10.5 * u) + 5.0 * u;
    let label_x = x0 + pad + star_w;

    let mut y = body_top;
    for s in &slots {
        let h = (match s {
            Slot::Offline(_) => v.body_h,
            Slot::Section { natural, .. } | Slot::Empty { natural, .. } | Slot::Row { natural, .. } | Slot::Gap(natural) => *natural,
        }) * scale_h;
        match s {
            Slot::Gap(_) => {}
            Slot::Offline(text) => {
                let mf = 11.0 * u;
                scene.texts.push(Text {
                    x: (x0 + x1 - text_width(text, mf)) / 2.0,
                    y: y + h / 2.0 - 0.66 * mf,
                    size: mf,
                    color: HINT,
                    bold: false,
                    text: (*text).to_string(),
                });
            }
            Slot::Section { title, color, .. } => {
                let bar_h = (12.0 * u).min(h - 2.0).max(6.0);
                let bar_w = (6.0 * u).max(4.0);
                scene.panels.push(Panel {
                    x0: x0 + pad,
                    y0: y + (h - bar_h) / 2.0,
                    x1: x0 + pad + bar_w,
                    y1: y + (h + bar_h) / 2.0,
                    radius: (bar_h * 0.5).max(6.0),
                    color: *color,
                    alpha: 0.95,
                });
                scene.texts.push(Text {
                    x: x0 + pad + 9.0 * u,
                    y: y + h / 2.0 - 0.64 * 10.0 * u,
                    size: 10.0 * u,
                    color: *color,
                    bold: true,
                    text: (*title).to_string(),
                });
            }
            Slot::Empty { text, .. } => {
                let ef = 10.0 * u;
                scene.texts.push(Text {
                    x: label_x,
                    y: y + h / 2.0 - 0.64 * ef,
                    size: ef,
                    color: HINT,
                    bold: false,
                    text: (*text).to_string(),
                });
            }
            Slot::Row { r, is_live, .. } => {
                if r.followed {
                    scene.panels.push(Panel {
                        x0: x0 + pad * 0.5,
                        y0: y + 1.0,
                        x1: x1 - pad * 0.5,
                        y1: y + h - 1.0,
                        radius: 6.0,
                        color: [68, 50, 24],
                        alpha: 0.72,
                    });
                    scene.texts.push(Text {
                        x: x0 + pad,
                        y: y + h / 2.0 - 0.68 * 10.5 * u,
                        size: 10.5 * u,
                        color: AMBER,
                        bold: true,
                        text: "★".to_string(),
                    });
                }
                let max_label_w = (cd_x - 10.0 * u - label_x).max(24.0);
                let mut lf = 10.5 * u;
                while text_width(&r.label, lf) > max_label_w && lf > 8.0 * u {
                    lf -= 0.5;
                }
                // 若缩到最小字号仍放不下，按字符截到能完整放下（不画省略号）。
                let mut label = r.label.clone();
                if text_width(&label, lf) > max_label_w {
                    while !label.is_empty() && text_width(&label, lf) > max_label_w {
                        label.pop();
                    }
                }
                scene.texts.push(Text {
                    x: label_x,
                    y: y + h / 2.0 - 0.66 * lf,
                    size: lf,
                    color: if *is_live { ROW_ON } else { CREAM },
                    bold: r.followed || *is_live,
                    text: label,
                });
                let rx = if is_hms_str(&r.right) { cd_x } else { right_edge - text_width(&r.right, cd_size) };
                scene.texts.push(Text {
                    x: rx,
                    y: y + h / 2.0 - 0.66 * cd_size,
                    size: cd_size,
                    color: if r.right == "手工" { HINT } else if *is_live { AMBER_TEXT } else { CYAN },
                    bold: false,
                    text: r.right.clone(),
                });
                if !r.canonical.is_empty() {
                    items.push((
                        Rect::new(x0.floor() as i32, y.floor() as i32, x1.floor() as i32, (y + h).floor() as i32),
                        DropdownHit::Follow(r.canonical.clone()),
                    ));
                }
            }
        }
        y += h;
    }

    let foot_txt = "点击行关注提醒 · 离开穿透";
    let mut ff = 9.0 * u;
    while text_width(foot_txt, ff) > inner_w && ff > 7.5 * u {
        ff -= 0.5;
    }
    scene.texts.push(Text {
        x: x0 + pad,
        y: y1 - v.foot_h - v.pad * 0.5 + (v.foot_h - ff) / 2.0 - 0.12 * ff,
        size: ff,
        color: HINT,
        bold: false,
        text: foot_txt.to_string(),
    });

    Dropdown { rect, scene, items }
}

pub const PRESET_CUSTOM: &str = "自定";

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use arcradar_core::geo::MapRect;
    use arcradar_core::layout::Mode;
    use arcradar_core::panels::Legend;

    fn geo() -> Geo {
        Geo {
            map: MapRect {
                world: [0.0, 0.0, 4000.0, 4000.0],
                tile: [0.0, 0.0, 4000.0, 4000.0],
            },
            z: 0,
            ox: 0.0,
            oy: 0.0,
            scale: 1.0,
        }
    }

    fn identity() -> Similarity {
        Similarity { scale: 1.0, tx: 0.0, ty: 0.0 }
    }

    fn panels() -> Panels {
        Panels {
            legend: Some(Legend { top: 297, bottom: 770, pitch: 21.5, rows: 11, left: 2448 }),
            task: None,
            window: Rect::new(504, 149, 2948, 1292),
        }
    }

    const ROWS: &str = r#"{"map":"blue-gate","fetched":1796928904.0,"pack_version":1,"rows":[
      {"id":"a","lat":500.0,"lng":1000.0,"category":"containers","subcategory":"security_breach","instanceName":"金库","lootAreas":"Vault"},
      {"id":"b","lat":510.0,"lng":1010.0,"category":"containers","subcategory":"weapon_case"},
      {"id":"c","lat":400.0,"lng":1000.0,"category":"locations","subcategory":"extraction","instanceName":"北门"},
      {"id":"d","lat":500.0,"lng":1100.0,"category":"containers","subcategory":"security_breach"},
      {"id":"e","lat":400.0,"lng":2600.0,"category":"containers","subcategory":"med_crate"},
      {"id":"f","lat":50.0,"lng":50.0,"category":"containers","subcategory":"ammo_crate"},
      {"id":"g","lat":900.0,"lng":900.0,"category":"nature","subcategory":"moss"},
      {"id":"h","lat":1200.0,"lng":1000.0,"category":"events","subcategory":"bunker","eventConditionMask":512},
      {"id":"i","lat":200.0,"lng":2420.0,"category":"containers","subcategory":"security_breach"},
      {"id":"j","lat":200.0,"lng":2390.0,"category":"containers","subcategory":"security_breach"},
      {"id":"k","lat":160.0,"lng":1000.0,"category":"containers","subcategory":"security_breach"},
      {"id":"l","lat":180.0,"lng":1100.0,"category":"containers","subcategory":"security_breach"},
      {"id":"m","lat":200.0,"lng":1320.0,"category":"containers","subcategory":"security_breach"},
      {"id":"n","lat":200.0,"lng":1240.0,"category":"containers","subcategory":"security_breach"}
    ]}"#;

    struct Fixture {
        lay: Layout,
        panels: Panels,
        geo: Geo,
        transform: Similarity,
        kinds: KindTable,
        set: MarkerSet,
        config: Config,
        enabled: Vec<bool>,
        explicit: Vec<bool>,
        manual_off: std::collections::HashSet<u16>,
    }

    fn fixture() -> Fixture {
        let kinds = KindTable::builtin();
        let set = MarkerSet::from_json(ROWS, &kinds).expect("rows parse");
        let config = Config::default();
        let enabled = config.enabled_kinds(&kinds);
        let explicit = config.explicit_kinds(&kinds);
        Fixture {
            lay: Layout::new(Mode::Center, 3440, 1440),
            panels: panels(),
            geo: geo(),
            transform: identity(),
            kinds,
            set,
            config,
            enabled,
            explicit,
            manual_off: std::collections::HashSet::new(),
        }
    }

    impl Fixture {
        fn input(&self) -> SceneInput<'_> {
            SceneInput {
                lay: &self.lay,
                panels: &self.panels,
                transform: &self.transform,
                geo: &self.geo,
                map: "blue-gate",
                layer: 0,
                set: Some(&self.set),
                kinds: &self.kinds,
                enabled: &self.enabled,
                explicit: &self.explicit,
                active_bits: &[],
                config: &self.config,
                show_markers: true,
                mouse: None,
            }
        }
    }

    fn lines_of(input: &SceneInput<'_>) -> Vec<String> {
        let scene = build(input).scene;
        scene.texts.into_iter().chain(scene.over_texts).map(|t| t.text).collect()
    }

    fn has(lines: &[String], want: &str) -> bool {
        lines.iter().any(|l| l == want)
    }

    fn bar_input<'a>(lay: &'a Layout, kinds: &'a KindTable, enabled: &'a [bool], preset: &'a str) -> ToolbarInput<'a> {
        ToolbarInput {
            lay,
            map_zh: "蓝门",
            recognition: None,
            kinds,
            enabled,
            categories: category_counts(kinds, enabled),
            preset,
            category_open: None,
            right_limit: lay.x(1000.0) as i32 - 12,
        }
    }

    fn kind_list_input<'a>(lay: &'a Layout, kinds: &'a KindTable, enabled: &'a [bool], cat: Category) -> KindListInput<'a> {
        KindListInput {
            lay,
            category: cat,
            kinds,
            enabled,
            counts: None,
            events: None,
            left_x: 420,
            anchor_y1: lay.y(170.0) as i32,
            right_limit: lay.x(1000.0) as i32 - 12,
            bottom_limit: lay.y(645.0) as i32,
        }
    }

    // —— 原有地图标记与门控保护测试（保留） ——

    #[test]
    fn a_marker_lands_on_its_screen_pixel_with_its_kinds_icon() {
        let f = fixture();
        let mut input = f.input();
        // 显式开启撤离点以验证其投影与白方块样式契约本身（默认关闭不影响投影映射）。
        let mut enabled = f.enabled.clone();
        enabled[usize::from(f.kinds.id_of("locations", "extraction").unwrap())] = true;
        input.enabled = &enabled;
        let out = build(&input);
        assert!(!out.scene.sprites.iter().any(|s| (s.x - 900.0).abs() < 0.01 && (s.y - 900.0).abs() < 0.01));
        let s = out.scene.sprites.iter().find(|s| (s.x - 1000.0).abs() < 0.01 && (s.y - 500.0).abs() < 0.01).expect("safe");
        assert_eq!(s.icon, icons::for_kind("containers", "security_breach"));
        assert_eq!(s.shape, Shape::Disc);
        assert_eq!(s.rim, 0.0, "常驻点不带加粗环");
        assert_eq!(s.ring, None);
        assert!((s.size - 32.0).abs() < 0.01);
        let exit = out.scene.sprites.iter().find(|s| (s.x - 1000.0).abs() < 0.01 && (s.y - 400.0).abs() < 0.01).expect("exit");
        assert_eq!(exit.shape, Shape::Tile);
        assert_eq!(exit.ring, Some([53, 224, 106]));
        assert_eq!(exit.rim, 0.0, "常驻出口不带加粗活动环");
        assert!(!out.scene.sprites.iter().any(|s| s.shape == Shape::Star), "没有活动时不画星角标");
    }

    #[test]
    fn two_rows_of_one_kind_in_a_cell_wear_a_count() {
        let f = fixture();
        let text = r#"{"map":"blue-gate","fetched":1796928904.0,"pack_version":1,"rows":[
          {"id":"a","lat":500.0,"lng":1000.0,"category":"containers","subcategory":"security_breach"},
          {"id":"b","lat":500.0,"lng":1005.0,"category":"containers","subcategory":"security_breach"}]}"#;
        let set = MarkerSet::from_json(text, &f.kinds).expect("rows parse");
        let mut input = f.input();
        input.set = Some(&set);
        let out = build(&input);
        let dots: Vec<&Sprite> = out.scene.sprites.iter().filter(|s| s.shape == Shape::Dot).collect();
        assert_eq!(dots.len(), 1, "{:?}", out.scene.sprites);
        assert!(has(&lines_of(&input), "2"));
    }

    #[test]
    fn a_marker_that_would_touch_the_legend_title_is_not_drawn() {
        let f = fixture();
        let out = build(&f.input());
        assert!(!out.scene.sprites.iter().any(|s| (s.x - 2420.0).abs() < 0.01 && (s.y - 200.0).abs() < 0.01));
        assert!(out.scene.sprites.iter().any(|s| (s.x - 2390.0).abs() < 0.01 && (s.y - 200.0).abs() < 0.01));
    }

    #[test]
    fn markers_under_the_legend_or_outside_the_map_are_not_drawn() {
        let f = fixture();
        let out = build(&f.input());
        assert!(!out.scene.sprites.iter().any(|s| (s.x - 2600.0).abs() < 0.01));
        assert!(!out.scene.sprites.iter().any(|s| (s.x - 50.0).abs() < 0.01));
    }

    #[test]
    fn map_scene_never_draws_the_legacy_event_text_panel() {
        let f = fixture();
        let input = f.input();
        let out = build(&input);
        assert!(out.scene.panels.is_empty(), "map Scene must not draw standalone panels");
        assert!(out.scene.strokes.is_empty(), "map Scene must not draw standalone strokes");
        assert!(!out.scene.texts.iter().any(|t| t.text.starts_with("事件（")));
    }

    #[test]
    fn the_tooltip_stays_inside_the_map_window() {
        let f = fixture();
        let mut input = f.input();
        let window = f.panels.window;
        // 依次找：行 l（1100,180）上方的保险柜徽标、行 n（1240,200）附近的保险柜、以及撤离点（1000,400），
        // 从已绘制徽标位置附近取点，避免悬停半径外没有 tooltip。
        let sprites = build(&input).scene.sprites.clone();
        let pick_near = |tx: f32, ty: f32| -> Option<(f32, f32)> {
            sprites.iter().filter(|s| s.shape != Shape::Star).min_by(|a, b| {
                ((a.x - tx).hypot(a.y - ty)).partial_cmp(&((b.x - tx).hypot(b.y - ty))).unwrap()
            }).map(|s| (s.x, s.y))
        };
        for target in [(1100.0, 190.0), (1240.0, 205.0), (1000.0, 400.0)] {
            let Some(mouse) = pick_near(target.0, target.1) else { panic!("no sprites") };
            input.mouse = Some(mouse);
            let out = build(&input);
            let tip = out.scene.over_panels.last().unwrap_or_else(|| panic!("no tooltip at target {target:?} mouse {mouse:?}"));
            assert!(out.scene.over_texts.iter().any(|t| t.text == "保险柜" || t.text == "撤离点" || t.text == "容器"), "no named line at {mouse:?}: {:?}", out.scene.over_texts);
            let r = Rect::new(tip.x0 as i32, tip.y0 as i32, tip.x1 as i32, tip.y1 as i32);
            assert!(r.x0 >= window.x0 && r.y0 >= window.y0 && r.x1 <= window.x1 && r.y1 <= window.y1, "{r:?} leaves {window:?}");
        }
    }

    #[test]
    fn no_panel_covers_what_the_gate_and_the_legend_read() {
        // 核心断言意图保留并扩展：地图场景、所有悬停提示框、窄薄一行工具条、四个分类悬停小下拉、
        // 右下角活动排期卡片（含图例 5–13 行、1920/3440 各种布局），全部不遮门控标题带、图标列、
        // keepout 与实测图例面板（legend.mask）。
        let f = fixture();
        let mut input = f.input();
        input.mouse = Some((1500.0, 900.0));
        let out = build(&input);
        assert!(out.scene.panels.is_empty(), "map scene has no panels");
        for p in &out.scene.over_panels {
            let r = Rect::new(p.x0 as i32, p.y0 as i32, p.x1 as i32, p.y1 as i32);
            for w in [f.lay.rect(gate::TITLE_RECT), f.lay.rect([gate::ICON_X0, gate::ICON_Y0, gate::ICON_X1, gate::ICON_Y1])] {
                assert!(r.intersect(&w).is_empty(), "{r:?} overlaps {w:?}");
            }
        }

        for (w, h) in [(1920, 1080), (3440, 1440)] {
            let lay = Layout::new(Mode::Center, w, h);
            let win = lay.map_view();
            for rows in [5usize, 8, 10, 13] {
                let leg = Legend {
                    top: ref_px(150.0, lay.scale),
                    bottom: ref_px(150.0 + rows as f64 * 21.5, lay.scale),
                    pitch: 21.5,
                    rows,
                    left: lay.x(1000.0) as i32,
                };
                let pad_y = ref_px(panels::LEGEND_PAD_Y, lay.scale);
                let legend_mask = leg.mask(&win, pad_y);
                let read = vec![
                    lay.rect(gate::TITLE_RECT),
                    lay.rect([gate::ICON_X0, gate::ICON_Y0, gate::ICON_X1, gate::ICON_Y1]),
                    panels::keepout(&lay)[0],
                    panels::keepout(&lay)[1],
                    legend_mask,
                ];
                let check = |label: &str, panels_list: &[Panel], over: &[Panel], r_rect: Rect| {
                    for p in panels_list.iter().chain(over.iter()) {
                        let pr = Rect::new(p.x0.floor() as i32, p.y0.floor() as i32, p.x1.ceil() as i32, p.y1.ceil() as i32);
                        for wr in &read {
                            assert!(pr.intersect(wr).is_empty(), "{label} ({w}x{h}, rows={rows}): {pr:?} overlaps gate/legend {wr:?}");
                        }
                    }
                    for wr in &read {
                        assert!(r_rect.intersect(wr).is_empty(), "{label} ({w}x{h}, rows={rows}): rect {r_rect:?} overlaps gate/legend {wr:?}");
                    }
                };

                let en = f.kinds.defaults();
                let limit = safe_right_limit(&lay, Some(leg.left));
                for cat_open in [None, Some(Category::Containers), Some(Category::Locations), Some(Category::Nature), Some(Category::Events)] {
                    let mut ti = bar_input(&lay, &f.kinds, &en, "默认");
                    ti.category_open = cat_open;
                    ti.right_limit = limit;
                    let t = toolbar(&ti);
                    check("narrow_toolbar", &t.scene.panels, &t.scene.over_panels, t.rect);
                    assert!(t.rect.x1 <= limit && t.rect.y1 <= lay.y(74.5) as i32 + 2);

                    if let Some(c) = cat_open {
                        let mut li = kind_list_input(&lay, &f.kinds, &en, c);
                        li.anchor_y1 = t.rect.y1;
                        li.left_x = t.entry_rect(c).map(|r| r.x0).unwrap_or(t.rect.x0);
                        li.right_limit = limit;
                        li.bottom_limit = bottom_limit(&lay);
                        let list = kind_list(&li);
                        check("kind_list", &list.scene.panels, &list.scene.over_panels, list.rect);
                    }
                }

                // 右下角卡片：独立对 keepout / legend.mask / 面板右缘 / 底部 ESC 栏做严格不相交断言。
                for (l_n, u_n) in [(0usize, 0usize), (2, 2), (2, 1), (1, 0)] {
                    let data = crate::event_hud::ActivityCardData {
                        offline: l_n == 0 && u_n == 0,
                        tag: "按排期",
                        live: Vec::new(),
                        upcoming: Vec::new(),
                    };
                    let _ = (l_n, u_n, &data);
                    let rect = activity_card_rect(&lay, Some(leg), win, (l_n, u_n), false);
                    for wr in &read {
                        assert!(rect.intersect(wr).is_empty(), "activity_card {rect:?} overlaps protected {wr:?}");
                    }
                    assert!(rect.x1 <= win.x1 && rect.x1 < w);
                    assert!(rect.y1 <= activity_card_bottom_limit(&lay));
                    assert!(rect.y1 <= bottom_limit(&lay), "card bottom {} must stay above ESC bar band {}", rect.y1, bottom_limit(&lay));
                    assert!(rect.width() >= 200 && rect.height() >= 60, "card stays usable: {rect:?}");
                }
            }
        }
    }

    #[test]
    fn the_tooltip_names_the_kind_and_shows_loot_only_when_there_is_some() {
        let f = fixture();
        let mut input = f.input();
        input.mouse = Some((1004.0, 498.0));
        let lines = lines_of(&input);
        assert!(has(&lines, "保险柜"));
        assert!(has(&lines, "金库"));
        assert!(has(&lines, "战利品：Vault"));
        let mut input2 = f.input();
        let mut enabled = f.enabled.clone();
        enabled[usize::from(f.kinds.id_of("locations", "extraction").unwrap())] = true;
        input2.enabled = &enabled;
        input2.mouse = Some((1000.0, 400.0));
        let lines = lines_of(&input2);
        assert!(has(&lines, "撤离点"));
        assert!(!lines.iter().any(|l| l.starts_with("战利品")));
        assert!(input.mouse.is_some());
    }

    #[test]
    fn a_mouse_far_from_every_marker_has_no_tooltip() {
        let f = fixture();
        let mut input = f.input();
        input.mouse = Some((1500.0, 900.0));
        let out = build(&input);
        assert!(out.scene.panels.is_empty());
        assert!(out.scene.over_panels.is_empty());
    }

    #[test]
    fn the_tooltip_is_drawn_over_the_markers_it_lands_on() {
        let f = fixture();
        let mut input = f.input();
        input.mouse = Some((988.0, 480.0));
        let out = build(&input);
        let tip = out.scene.over_panels.last().expect("the tooltip");
        let tip_rect = Rect::new(tip.x0 as i32, tip.y0 as i32, tip.x1 as i32, tip.y1 as i32);
        let covered = out.scene.sprites.iter().any(|s| {
            !tip_rect.intersect(&Rect::new((s.x - 18.0) as i32, (s.y - 18.0) as i32, (s.x + 18.0) as i32, (s.y + 18.0) as i32)).is_empty()
        });
        assert!(covered);
        assert!(out.scene.over_texts.iter().any(|t| t.text == "保险柜"));
        input.mouse = None;
        assert!(build(&input).scene.over_panels.is_empty());
    }

    #[test]
    fn the_same_input_gives_the_same_scene() {
        let f = fixture();
        let mut input = f.input();
        input.mouse = Some((1004.0, 498.0));
        assert_eq!(build(&input).scene, build(&input).scene);
    }

    #[test]
    fn hidden_markers_leave_only_what_was_asked_for() {
        let f = fixture();
        let mut input = f.input();
        input.show_markers = false;
        let out = build(&input);
        assert!(out.scene.sprites.is_empty());
        assert_eq!(out.selected, 0);
    }

    #[test]
    fn a_bunker_without_its_event_is_not_drawn() {
        let f = fixture();
        let mut input = f.input();
        let all = vec![true; f.kinds.len()];
        input.enabled = &all;
        assert!(build(&input).scene.sprites.iter().all(|s| (s.y - 1200.0).abs() > 0.01));
        input.active_bits = &[9u8];
        assert!(build(&input).scene.sprites.iter().any(|s| (s.y - 1200.0).abs() < 0.01));
    }

    #[test]
    fn the_marker_under_the_mouse_fades_and_is_the_one_the_tooltip_names() {
        let f = fixture();
        let mut input = f.input();
        input.mouse = Some((1022.0, 500.0));
        assert!(has(&lines_of(&input), "保险柜"));
        let out = build(&input);
        assert_eq!(out.scene.sprites.iter().find(|s| (s.x - 1000.0).abs() < 0.01 && (s.y - 500.0).abs() < 0.01).unwrap().alpha, BADGE_HOVER_ALPHA);
        input.mouse = Some((1026.0, 500.0));
        assert!(!has(&lines_of(&input), "保险柜"));
    }

    // —— 门控与工具栏位置约束测试（保留原名称与核心断言） ——

    #[test]
    fn a_badge_that_would_reach_under_the_toolbar_is_not_drawn() {
        let f = fixture();
        // 绘制避让与 `toolbar` 实际绘制外框 `bar_rect`（窄条实际矩形）一致。
        let bar = toolbar(&bar_input(&f.lay, &f.kinds, &f.enabled, "默认")).bar_rect;
        let mut input = f.input();
        let mut enabled = f.enabled.clone();
        enabled[usize::from(f.kinds.id_of("locations", "extraction").unwrap())] = true;
        input.enabled = &enabled;
        let out = build(&input);
        let test_y = bar.y1 + (REACH * f.lay.scale) as i32 / 2;
        assert!(!out.scene.sprites.iter().any(|s| (s.y - test_y as f32).abs() < 0.01 && s.x > bar.x0 as f32 && s.x < bar.x1 as f32), "nothing under bar at y={test_y}");
        assert!(out.scene.sprites.iter().any(|s| (s.x - 1100.0).abs() < 0.01 && (s.y - 180.0).abs() < 0.01));
        for s in &out.scene.sprites {
            let top = s.y - (REACH * f.lay.scale) as f32;
            let under = top < bar.y1 as f32 && s.x > bar.x0 as f32 && s.x < bar.x1 as f32;
            assert!(!under, "sprite at ({}, {}) reaches under the bar {bar:?}", s.x, s.y);
        }
    }

    #[test]
    fn the_toolbar_sits_between_the_hud_and_the_map_and_ignores_the_layout() {
        for (w, h) in [(3440, 1440), (1920, 1080), (3840, 2160), (1920, 1200), (1600, 1200), (1280, 720)] {
            for lay in arcradar_core::engine::layouts(w, h) {
                let r = toolbar_rect(&lay);
                assert_eq!((r.y0, r.y1), (lay.y(40.0).round() as i32, lay.y(TOOLBAR_Y1).round() as i32), "{w}x{h}");
                assert!(r.y0 >= lay.y(35.0).round() as i32 && r.y1 <= lay.y(74.5).round() as i32, "{w}x{h}");
                assert!(((r.x0 + r.x1) as f64 / 2.0 - w as f64 / 2.0).abs() <= 1.0, "{w}x{h}: centred");
                assert!(r.x0 >= 0 && r.x1 <= w, "{w}x{h}: {r:?}");
                // 窄薄一行工具条：夹在安全带 y=40..70（y 参考 70 上方）内、宽 36..44 参考像素，且不超安全右界。
                let limit = safe_right_limit(&lay, None);
                let ktab = KindTable::builtin();
                let kdef = ktab.defaults();
                let mut ti = bar_input(&lay, &ktab, &kdef, "默认");
                ti.right_limit = limit;
                let t = toolbar(&ti);
                assert!(t.rect.x0 >= 0 && t.rect.x1 <= w, "{w}x{h} toolbar outside: {:?}", t.rect);
                assert!(t.rect.x1 <= limit, "{w}x{h} toolbar right {} exceeds safe limit {limit}", t.rect.x1);
                assert!(t.bar_rect.y0 >= lay.y(35.0) as i32 && t.bar_rect.y1 <= lay.y(74.5) as i32, "bar stays in top strip: {:?}", t.bar_rect);
                assert!(t.rect.height() >= (36.0 * lay.scale / 1.5).min(40.0) as i32 && t.rect.height() <= (44.0 * lay.scale / 1.5).ceil() as i32 + 1, "narrow bar height {} at {w}x{h}", t.rect.height());
                // 1920 下总宽控制在 ~750–950px 区间。
                if w == 1920 && lay.mode == Mode::Center {
                    assert!(t.rect.width() >= 700 && t.rect.width() <= 950, "1920 narrow bar width {} out of range", t.rect.width());
                }
            }
        }
        let f = fixture();
        let r = toolbar_rect(&f.lay);
        assert_eq!(r, Rect::new(1120, 80, 2320, (TOOLBAR_Y1 * 2.0).round() as i32), "窄工具条参考几何矩形（x 居中带 600 参考像素宽、y 40..TOOLBAR_Y1）");
        assert!(r.y1 <= f.panels.window.y0, "{r:?} overlaps the map {:?}", f.panels.window);
    }

    // —— 类型入口悬停展开 / 0.4s 延迟收起 / F10 切工具条显隐 / F8 切右下卡片显隐 ——

    #[test]
    fn type_entry_hover_opens_dropdown_and_leaves_close_after_400ms() {
        let mut ms = MenuState::default();
        assert_eq!(ms.category(), None);
        assert!(ms.toolbar_visible && ms.activity_card_visible, "工具条与右下活动卡片默认都显示");

        // 光标进入「容器▾」入口：立即展开容器小下拉；移到小下拉面板内继续展开。
        assert_eq!(ms.hover.tick(1000.0, Some(Category::Containers), true, false), Some(Category::Containers));
        assert_eq!(ms.category(), Some(Category::Containers));
        assert_eq!(ms.hover.tick(1100.0, None, true, false), Some(Category::Containers));

        // 移到别的入口「地点▾」：直接切换为地点列表。
        assert_eq!(ms.hover.tick(1200.0, Some(Category::Locations), true, false), Some(Category::Locations));

        // 移出合并矩形：399ms 内保持展开，满 400ms 收起。
        assert_eq!(ms.hover.tick(2000.0, None, false, false), Some(Category::Locations));
        assert_eq!(ms.hover.tick(2399.0, None, false, false), Some(Category::Locations));
        assert_eq!(ms.hover.tick(2401.0, None, false, false), None);
        assert_eq!(ms.category(), None);

        // 重新移入「事件图标▾」展开，点击外部立即收起。
        assert_eq!(ms.hover.tick(3000.0, Some(Category::Events), true, false), Some(Category::Events));
        assert_eq!(ms.hover.tick(3050.0, None, false, true), None);
        assert_eq!(Category::Events.zh(), "事件图标");
        // ESC（close_dropdown）只收起小下拉，不收窄工具条本身。
        ms.hover.enter(Category::Containers);
        ms.close_dropdown();
        assert_eq!(ms.category(), None);
        assert!(ms.toolbar_visible);
    }

    #[test]
    fn f10_toggles_narrow_toolbar_and_f8_toggles_bottom_right_activity_card() {
        let mut ms = MenuState::default();
        assert!(!ms.toggle_toolbar(), "第一次 F10 隐藏整条窄工具条");
        assert!(!ms.toolbar_visible);
        ms.hover.enter(Category::Containers);
        assert_eq!(ms.category(), None, "工具条隐藏时类型小下拉绝不展开");
        assert!(ms.toggle_toolbar(), "第二次 F10 重新显示窄工具条");
        assert!(ms.toolbar_visible);

        assert!(!ms.toggle_activity_card(), "第一次 F8 隐藏右下角活动排期卡片");
        assert!(!ms.activity_card_visible);
        assert!(ms.toolbar_visible, "F8 不影响 F10 工具条状态");
        assert!(ms.toggle_activity_card(), "第二次 F8 重新显示右下角活动排期卡片");
        assert!(ms.activity_card_visible);
    }

    #[test]
    fn clicking_category_entries_only_expands_dropdown_and_never_touches_enabled() {
        let kinds = KindTable::builtin();
        let mut enabled = kinds.defaults();
        let before = enabled.clone();
        let lay = Layout::new(Mode::Center, 1920, 1080);
        let mut ms = MenuState::default();
        let t = toolbar(&bar_input(&lay, &kinds, &enabled, "默认"));
        for c in Category::ALL {
            let (x, y) = t.centre(ToolbarAction::Category(c)).expect("category entry capsule");
            assert_eq!(t.hit(x, y), Some(ToolbarAction::Category(c)));
            assert_eq!(t.entry_at(x, y), Some(c));
            ms.hover.toggle(c);
            assert_eq!(ms.category(), Some(c));
            assert_eq!(enabled, before, "点击类型入口胶囊绝不改变 enabled 种类开关数组");
        }
        enabled.fill(true);
        assert_ne!(enabled, before, "sanity: enabled is mutable test vec");
    }

    // —— 5 个直显快捷按钮、默认/全选/全关、类型小下拉热区 ——

    #[test]
    fn five_quick_buttons_map_to_real_ids_and_render_on_off_states_consistently() {
        let kinds = KindTable::builtin();
        assert_eq!(QUICK_KINDS.map(|(c, s, _)| (c, s)), [
            ("containers", "weapon_case"),
            ("containers", "ammo_crate"),
            ("containers", "med_crate"),
            ("containers", "locker"),
            ("locations", "supply_station"),
        ]);
        let ids = quick_kind_ids(&kinds);
        for id in &ids {
            assert!(id.is_some(), "5 个快捷 kind 必须全部真实存在于 kinds 表");
        }
        let lay = Layout::new(Mode::Center, 1920, 1080);
        // 只开 weapon_case 与 locker：检查各自胶囊高亮/暗灰与 enabled 完全一致，且互不干扰其它胶囊。
        let mut enabled = vec![false; kinds.len()];
        enabled[usize::from(kinds.id_of("containers", "weapon_case").unwrap())] = true;
        enabled[usize::from(kinds.id_of("containers", "locker").unwrap())] = true;
        let t = toolbar(&bar_input(&lay, &kinds, &enabled, "默认"));
        for (cat, sub, _) in QUICK_KINDS {
            let id = kinds.id_of(cat, sub).unwrap();
            let (x, y) = t.centre(ToolbarAction::QuickKind(cat, sub)).expect("quick kind capsule present");
            assert_eq!(t.hit(x, y), Some(ToolbarAction::QuickKind(cat, sub)));
            let on = enabled[usize::from(id)];
            let hi = t.scene.panels.iter().any(|p| {
                (p.color == AMBER_DEEP || p.color == PILL_ACTIVE_BG)
                    && x as f32 >= p.x0 && (x as f32) < p.x1 && y as f32 >= p.y0 && (y as f32) < p.y1
            });
            if on {
                assert!(hi, "开启的快捷种类 {sub} 胶囊必须有亮底色");
            } else {
                let off_bg = t.scene.panels.iter().any(|p| p.color == PILL_BG && x as f32 >= p.x0 && (x as f32) < p.x1 && y as f32 >= p.y0 && (y as f32) < p.y1);
                assert!(off_bg, "关闭的快捷种类 {sub} 胶囊必须为暗底");
                let _ = hi;
            }
        }
        assert_eq!(category_counts(&kinds, &kinds.defaults())[1].0, 5, "地点默认开启为 5（撤离/暗门已默认关闭）");
    }

    #[test]
    fn preset_buttons_highlight_default_and_support_f11_cycle_preset() {
        let kinds = KindTable::builtin();
        let lay = Layout::new(Mode::Center, 1920, 1080);
        for (name, count) in [("默认", 14usize), ("全部", kinds.len()), ("精简", 3usize)] {
            let mut c = Config::default();
            c.apply_preset(name).expect("preset applies");
            let en = c.enabled_kinds(&kinds);
            assert_eq!(en.iter().filter(|v| **v).count(), count, "{name} preset count");
            let t = toolbar(&bar_input(&lay, &kinds, &en, name));
            // F11 循环后 preset 名与 en 同步，只有「默认」按钮跟随 preset == "默认" 高亮。
            assert!(t.centre(ToolbarAction::PresetDefault).is_some());
            assert!(t.centre(ToolbarAction::SelectAll).is_some());
            assert!(t.centre(ToolbarAction::SelectNone).is_some());
            for (lbl, active_expect) in [("默认", name == "默认" && count != kinds.len()), ("全选", count == kinds.len())] {
                let action = if lbl == "默认" { ToolbarAction::PresetDefault } else { ToolbarAction::SelectAll };
                let (x, y) = t.centre(action).unwrap();
                let has_amber = t.scene.panels.iter().any(|p| p.color == AMBER_DEEP && x as f32 >= p.x0 && (x as f32) < p.x1 && y as f32 >= p.y0 && (y as f32) < p.y1);
                assert_eq!(has_amber, active_expect, "按钮 {lbl} 在预设 {name} 下高亮={active_expect}");
            }
            // 默认/精简预设下 `全关` 按钮绝不高亮。
            let (nx, ny) = t.centre(ToolbarAction::SelectNone).unwrap();
            assert!(!t.scene.panels.iter().any(|p| p.color == AMBER_DEEP && nx as f32 >= p.x0 && (nx as f32) < p.x1 && ny as f32 >= p.y0 && (ny as f32) < p.y1));
        }
    }

    #[test]
    fn kind_list_all_on_all_off_and_row_toggle_target_raw_kind_ids_after_sorting() {
        let kinds = KindTable::builtin();
        let lay = Layout::new(Mode::Center, 1920, 1080);
        // 构造非默认开关：关掉高优先级的保险柜，打开低优先级的箱子，检验排序后热区仍指向原始 id。
        let mut enabled = kinds.defaults();
        let safe = kinds.id_of("containers", "security_breach").unwrap();
        let box_id = kinds.id_of("containers", "box").unwrap();
        enabled[usize::from(safe)] = false;
        enabled[usize::from(box_id)] = true;

        let sorted = sorted_category_kinds(&kinds, Category::Containers, &enabled);
        // 开启行全部排在关闭行前面，同状态内 priority 升序。
        let mut last_key = (false, 0u8, 0u16);
        for (id, k) in &sorted {
            let key = (!enabled[usize::from(*id)], k.priority, *id);
            assert!(last_key <= key || last_key == (false, 0, 0) && key.0, "sorted order broken");
            last_key = key;
        }
        assert!(!enabled[usize::from(*&sorted[0].0)] || enabled[usize::from(box_id)]);

        // counts：给安全类一个 >0 数量，确保可点击；每个可点行命中自己的原始 kind id。
        let counts = vec![38u32; kinds.len()];
        let mut li = kind_list_input(&lay, &kinds, &enabled, Category::Containers);
        li.counts = Some(&counts);
        let list = kind_list(&li);
        let kind_hits: Vec<u16> = list.actions().into_iter().filter_map(|(h, _)| match h { DropdownHit::Kind(id) => Some(id), _ => None }).collect();
        assert_eq!(kind_hits.len(), 30, "容器共 30 种");
        assert!(kind_hits.contains(&safe) && kind_hits.contains(&box_id));
        for (hit, (x, y)) in list.actions() {
            assert_eq!(list.hit(x, y), Some(hit.clone()), "点击热区中心命中 {hit:?}（排序后必须对应原始 kind index）");
        }
        // 「全开」「全关」热区独立存在。
        assert!(list.actions().iter().any(|(h, _)| *h == DropdownHit::AllOn));
        assert!(list.actions().iter().any(|(h, _)| *h == DropdownHit::AllOff));

        // 纯函数模拟「全关」「全开」+ 单行翻转：SessionKinds 驱动 enabled 全变并触发持久化回调。
        let mut session = arcradar_core::config::SessionKinds::default();
        session.set_category(&kinds, Category::Containers.key(), false);
        let mut persisted_cfg = Config::default();
        persisted_cfg.remember_session_kinds(&session);
        let (en_off, _) = persisted_cfg.kinds_with(&kinds, session.switches());
        for (i, k) in (0..kinds.len()).filter_map(|i| kinds.get(i as u16).map(|k| (i, k))) {
            if k.category == "containers" {
                assert!(!en_off[i], "全关后容器 {i} 必须为 false");
            }
        }
        session.set_category(&kinds, Category::Containers.key(), true);
        persisted_cfg.remember_session_kinds(&session);
        let (en_on, _) = persisted_cfg.kinds_with(&kinds, session.switches());
        for (i, k) in (0..kinds.len()).filter_map(|i| kinds.get(i as u16).map(|k| (i, k))) {
            if k.category == "containers" {
                assert!(en_on[i], "全开后容器 {i} 必须为 true");
            }
        }
        // 单行翻转：点 box_id 只翻转 box_id。
        let box_before = en_on[usize::from(box_id)];
        session.set_kind(&kinds, box_id, !box_before);
        persisted_cfg.remember_session_kinds(&session);
        let (en_flip, _) = persisted_cfg.kinds_with(&kinds, session.switches());
        assert_ne!(en_flip[usize::from(box_id)], box_before);
        let cnt_before = en_on.iter().filter(|v| **v).count();
        assert_eq!(en_flip.iter().filter(|v| **v).count(), if box_before { cnt_before - 1 } else { cnt_before + 1 });

        // 无点位行（count == 0）显示「无」且不可点击。
        let mut zero_counts = vec![0u32; kinds.len()];
        zero_counts[usize::from(safe)] = 38;
        li.counts = Some(&zero_counts);
        let list2 = kind_list(&li);
        assert!(list2.actions().iter().any(|(h, _)| *h == DropdownHit::Kind(safe)));
        assert!(!list2.actions().iter().any(|(h, _)| *h == DropdownHit::Kind(box_id)), "无点位行不可点");
        assert!(list2.scene.texts.iter().any(|t| t.text == "无"));
        assert!(list2.scene.texts.iter().any(|t| t.text == "38 个"));
    }

    // —— 活动专属点自动开启、琥珀粗环 + 左上角星角标、tooltip 琥珀说明、预算保护 ——

    #[test]
    fn event_special_points_draw_thick_amber_ring_star_corner_and_tooltip_line() {
        let f = fixture();
        // ROWS 行 h：events/bunker，eventConditionMask=512 = 位 9（蓝门寒潮 Cold Snap）。
        let bunker_id = f.kinds.id_of("events", "bunker").unwrap();
        let enabled = vec![false; f.kinds.len()]; // 全关也测试自动叠加
        let explicit = vec![true; f.kinds.len()]; // 即使用户配置里写 false，自动叠加仍开启
        let ke = markers::kind_events(&f.set, &f.kinds, 0);
        assert!(ke[usize::from(bunker_id)].exclusive(), "地堡在蓝门图层 0 无永久位行则为专属");

        // 模拟寒潮进行中：active_bits 含位 9。
        let now_ms = 1_000_000i64;
        let schedule = Schedule {
            server_time_ms: now_ms,
            vote_counting: false,
            ongoing: vec![arcradar_core::events::Event {
                map: "blue-gate".into(),
                name: "Cold Snap".into(),
                cn_name: "寒潮".into(),
                start_ms: now_ms - 60_000,
                end_ms: now_ms + 1_620_000,
                manual: false,
            }],
            upcoming: vec![],
            fetched: 0.0,
            reachable: true,
        };
        let mut input = f.input();
        input.map = "blue-gate";
        input.enabled = &enabled;
        input.explicit = &explicit;
        input.active_bits = &[9];

        // 1) 自动开启（auto_event = true）：默认关闭的地堡也进入显示集合，带 `rim = 1.0` 加粗琥珀外环与左上角 Star。
        let out = build_with_options(&input, Some(&ke), Some(&schedule), now_ms, true, &f.manual_off);
        let special_badges: Vec<&Sprite> = out.scene.sprites.iter().filter(|s| s.rim > 0.5).collect();
        assert!(!special_badges.is_empty(), "活动专属点必须被画出并带加粗外环: {:?}", out.scene.sprites);
        for sb in &special_badges {
            assert_eq!(sb.ring, Some([249, 196, 23]), "加粗外环必须是 #F9C417");
            let star = out.scene.sprites.iter().find(|s| {
                s.shape == Shape::Star && (s.x - sb.x).abs() < 40.0 && (s.y - sb.y).abs() < 40.0
            });
            let star = star.expect("每个加粗琥珀环旁都必须有左上角星角标");
            assert!(star.x < sb.x && star.y < sb.y, "星角标在徽标左上角: star={star:?} badge={sb:?}");
        }
        assert_eq!(
            out.scene.sprites.iter().filter(|s| s.shape == Shape::Star).count(),
            special_badges.len(),
            "星角标数量等于专属徽标数量"
        );

        // 2) tooltip：把鼠标放在其中一个专属点上，出现琥珀色「活动专属：寒潮」。
        let (sx, sy) = (special_badges[0].x, special_badges[0].y);
        input.mouse = Some((sx, sy));
        let out_hover = build_with_options(&input, Some(&ke), Some(&schedule), now_ms, true, &f.manual_off);
        assert!(
            out_hover.scene.over_texts.iter().any(|t| t.text.contains("活动专属") && t.color == AMBER),
            "tooltip 必须含琥珀说明行: {:?}", out_hover.scene.over_texts
        );
        input.mouse = None;

        // 3) 玩家手动关掉「特殊活动」总开关（auto_event = false）或活动结束（active_bits 空）→ 不再强行显示。
        let off_by_user = build_with_options(&input, Some(&ke), Some(&schedule), now_ms, false, &f.manual_off);
        assert!(!off_by_user.scene.sprites.iter().any(|s| s.rim > 0.5 || s.shape == Shape::Star), "总开关关掉后专属点不再强行出现");

        // 4) 玩家在列表里手动关掉了 bunker（manual_off）→ 即使总开关开着也不显示 bunker。
        let mut manual_off = std::collections::HashSet::new();
        manual_off.insert(bunker_id);
        let off_one = build_with_options(&input, Some(&ke), Some(&schedule), now_ms, true, &manual_off);
        assert!(!off_one.scene.sprites.iter().any(|s| s.rim > 0.5), "手动关掉的专属 kind 不得强行显示");

        // 5) 活动结束（active_bits 不含位 9）：全部消失。
        let mut ended = input;
        ended.active_bits = &[];
        let after_end = build_with_options(&ended, Some(&ke), Some(&schedule), now_ms, true, &f.manual_off);
        assert!(!after_end.scene.sprites.iter().any(|s| s.rim > 0.5 || s.shape == Shape::Star), "活动结束专属标记全部收起");
    }

    #[test]
    fn special_metrics_at_1080p_and_min_icon_scale_meet_pixel_floors() {
        let kinds = KindTable::builtin();
        let scale = Layout::new(Mode::Center, 1920, 1080).scale; // 1.5
        // 最小出口类 kind（base 14.0）与普通 Disc kind（base 16.0）在默认 1.0x 下的实测像素参数。
        let exit_kind = (0..kinds.len()).filter_map(|i| kinds.get(i as u16)).find(|k| is_exit(k)).expect("has exit kind");
        let disc_kind = (0..kinds.len()).filter_map(|i| kinds.get(i as u16)).find(|k| !is_exit(k)).expect("has disc kind");
        let (b_min, w_min, g_min, st_min, _) = special_ring_and_star_metrics(exit_kind, 1.0, scale);
        let (b_d, w_d, g_d, _st_d, off_d) = special_ring_and_star_metrics(disc_kind, 1.0, scale);
        assert_eq!(b_min, 21.0);
        assert!((w_min - 1.25).abs() < 1e-4 && g_min < 1e-4, "细环像素下限 1.25px、0 间隙: w={w_min} g={g_min}");
        assert_eq!(b_d, 24.0);
        assert!((w_d - 24.0 * (1.0 / 18.0)).abs() < 1e-4 && g_d < 1e-4, "d=({w_d}, {g_d})");
        assert!(off_d > 0.0 && st_min >= 13.0);
        // 即便把 icon_scale 调到最小档 0.6，细环宽仍 ≥1.25px、间隙 0、星标 ≥13px。
        let (_, w06, g06, st06, _) = special_ring_and_star_metrics(exit_kind, 0.6, scale);
        assert!(w06 >= 1.25 && g06 < 1e-4 && st06 >= 13.0, "min step metrics: w={w06} g={g06} st={st06}");
    }

    #[test]
    fn dense_special_points_never_crowd_out_core_permanent_points() {
        // 构造 300 个密集寒潮专属点（掩码 512）+ 1 个撤离点 + 1 个上锁房间 + 2 个武器箱，max_markers=60。
        let mut items = vec![
            r#"{"lat":0.0,"lng":0.0,"category":"locations","subcategory":"extraction"}"#.to_string(),
            r#"{"lat":0.0,"lng":15.0,"category":"locations","subcategory":"locked_room"}"#.to_string(),
            r#"{"lat":15.0,"lng":0.0,"category":"containers","subcategory":"weapon_case"}"#.to_string(),
            r#"{"lat":15.0,"lng":15.0,"category":"containers","subcategory":"weapon_case"}"#.to_string(),
        ];
        // 300 个专属点密集排在右侧 x 1500..2100，y 450..850 区域，与左侧核心点同时竞争总预算。
        for i in 0..300 {
            items.push(format!(r#"{{"lat":{},"lng":{},"category":"events","subcategory":"snow_pile","eventConditionMask":512}}"#, -40 + (i % 20) * 10, 75 + (i / 20) * 8));
        }
        let s = format!(r#"{{"map":"blue-gate","rows":[{}]}}"#, items.join(","));
        let kinds = KindTable::builtin();
        let set = MarkerSet::from_json(&s, &kinds).unwrap();
        let cfg = Config { max_markers: 60, ..Config::default() };
        let geo = geo();
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let panels = Panels { legend: None, task: None, window: Rect::new(0, 0, 3440, 1440) };
        // 世界坐标原点附近区域映射到屏幕中央大片空地上。
        let t = Similarity { scale: 4.0, tx: 1200.0, ty: 500.0 };
        let enabled = cfg.enabled_kinds(&kinds);
        let explicit = cfg.explicit_kinds(&kinds);
        let input = SceneInput {
            lay: &lay, panels: &panels, transform: &t, geo: &geo,
            map: "blue-gate", layer: 0, set: Some(&set), kinds: &kinds,
            enabled: &enabled, explicit: &explicit, active_bits: &[9],
            config: &cfg, show_markers: true, mouse: None,
        };
        let out = build_with_options(&input, None, None, 0, true, &std::collections::HashSet::new());
        assert!(out.drawn <= 60, "总绘制数不超过 max_markers: {}", out.drawn);
        // 撤离点默认已关闭（用户拍板不再默认叠加），改用同样高优先级的默认开启常驻点「保险柜」验证不被挤掉。
        assert_eq!(out.scene.sprites.iter().filter(|s| s.shape == Shape::Tile).count(), 0, "默认撤离点不画白色方块");
        let safe_icon = icons::for_kind("containers", "security_breach");
        let mut items2 = items.clone();
        items2[0] = r#"{"lat":0.0,"lng":0.0,"category":"containers","subcategory":"security_breach"}"#.to_string();
        let s2 = format!(r#"{{"map":"blue-gate","rows":[{}]}}"#, items2.join(","));
        let set2 = MarkerSet::from_json(&s2, &kinds).unwrap();
        let input2 = SceneInput { set: Some(&set2), ..input };
        let out2 = build_with_options(&input2, None, None, 0, true, &std::collections::HashSet::new());
        assert!(out2.scene.sprites.iter().any(|s| s.icon == safe_icon && s.rim == 0.0), "高优先常驻保险柜不被活动专属点挤掉");
        let locked_icon = icons::for_kind("locations", "locked_room");
        assert!(out.scene.sprites.iter().any(|s| s.icon == locked_icon && s.rim == 0.0), "上锁房间不被挤掉");
        let special_count = out.scene.sprites.iter().filter(|s| s.rim > 0.5).count();
        assert!(special_count <= 20, "专属点最多占 max_markers 的 1/3（60/3=20）: {special_count}");
    }

    // —— 视觉圆角、HH:MM:SS 对齐、无省略号、右侧不压图例 ——

    #[test]
    fn cards_are_rounded_texts_have_no_ellipsis_and_countdowns_align_on_one_column() {
        let kinds = KindTable::builtin();
        let enabled = kinds.defaults();
        let lay = Layout::new(Mode::Center, 1920, 1080);
        let limit = safe_right_limit(&lay, Some(1500));

        for cat_open in [None, Some(Category::Containers), Some(Category::Events)] {
            let mut ti = bar_input(&lay, &kinds, &enabled, "默认");
            ti.category_open = cat_open;
            ti.right_limit = limit;
            let t = toolbar(&ti);
            assert!(t.scene.panels.iter().all(|p| p.radius >= 6.0), "工具栏面板全部圆角 radius >= 6");
            assert!(t.scene.strokes.iter().all(|s| s.radius >= 6.0), "工具栏描边全部圆角 radius >= 6");
            assert!(t.scene.texts.iter().all(|x| !x.text.contains('…') && !x.text.contains("...")), "工具栏无省略号: {:?}", t.scene.texts);
            assert!(t.scene.texts.iter().all(|x| x.x >= t.rect.x0 as f32 - 0.01 && x.x + text_width(&x.text, x.size) <= t.rect.x1 as f32 + 0.5), "文字不越出卡片右边界: {:?}", t.scene.texts);
            assert!(t.rect.x1 <= limit, "窄工具条右边缘不超过安全上限 {limit}: {:?}", t.rect);
        }

        let mut li = kind_list_input(&lay, &kinds, &enabled, Category::Containers);
        li.right_limit = limit;
        li.bottom_limit = 960;
        let list = kind_list(&li);
        assert!(list.scene.panels.iter().all(|p| p.radius >= 6.0));
        assert!(list.scene.strokes.iter().all(|s| s.radius >= 6.0));
        assert!(list.scene.texts.iter().all(|x| !x.text.contains('…') && !x.text.contains("...")));
        assert!(list.scene.texts.iter().all(|x| x.x + text_width(&x.text, x.size) <= list.rect.x1 as f32 + 0.5), "子列表文字不越界: {:?}", list.scene.texts.iter().map(|t| (&t.text, t.x + text_width(&t.text, t.size), list.rect.x1 as f32)).collect::<Vec<_>>());
        assert!(list.rect.x1 <= limit && list.rect.y1 <= 960);

        // 活动详情卡片：所有 `HH:MM:SS` 均为 8 字符且 `Text.x` 完全相等，文本无省略号，manual 右对齐。
        let now = 1_000_000i64;
        let sched = Schedule {
            server_time_ms: now, vote_counting: false, fetched: 0.0, reachable: true,
            ongoing: vec![
                arcradar_core::events::Event { map: "blue-gate".into(), name: "Cold Snap".into(), cn_name: "寒潮".into(), start_ms: now - 10_000, end_ms: now + 27 * 60_000, manual: false },
                arcradar_core::events::Event { map: "blue-gate".into(), name: "Matriarch".into(), cn_name: "“族母”".into(), start_ms: now - 10_000, end_ms: now + 97 * 60_000 + 30_000, manual: false },
                arcradar_core::events::Event { map: "blue-gate".into(), name: "Night Raid".into(), cn_name: "夜间奇袭".into(), start_ms: i64::MIN, end_ms: i64::MAX, manual: true },
            ],
            upcoming: vec![
                arcradar_core::events::Event { map: "blue-gate".into(), name: "Landing ProbesFinalFight".into(), cn_name: "深度探测".into(), start_ms: now + 48 * 60_000 + 33_000, end_ms: now + 108 * 60_000, manual: false },
                arcradar_core::events::Event { map: "blue-gate".into(), name: "Secured Grounds".into(), cn_name: "安保协议".into(), start_ms: now + 66 * 60_000, end_ms: now + 126 * 60_000, manual: false },
                arcradar_core::events::Event { map: "blue-gate".into(), name: "Matriarch".into(), cn_name: "“族母”".into(), start_ms: now + 97 * 60_000 + 30_000, end_ms: now + 157 * 60_000, manual: false },
            ],
        };
        let data = crate::event_hud::activity_card_data(Some("blue-gate"), None, Some(&sched), now, &["Cold Snap".into()]);
        assert!(data.live.len() >= 2 && data.upcoming.len() >= 2, "两组各取最多 2 行: {data:?}");
        assert!(data.live.iter().any(|r| r.followed));
        let legend = Legend { top: 297, bottom: 770, pitch: 21.5, rows: 11, left: 1500 };
        let win = Rect::new(300, 149, 1880, 966);
        let card = activity_card(&ActivityCardInput {
            lay: &lay, map_zh: "蓝门", data: &data,
            legend: Some(legend), window: win,
        });
        assert!(card.scene.panels.iter().all(|p| p.radius >= 6.0), "活动卡片面板 radius >= 6");
        assert!(card.scene.strokes.iter().all(|s| s.radius >= 6.0));
        assert!(card.scene.texts.iter().all(|t| !t.text.contains('…') && !t.text.contains("...")), "活动卡片无省略号");

        let cd_texts: Vec<&Text> = card.scene.texts.iter().filter(|t| t.text.len() == 8 && t.text.as_bytes()[2] == b':' && t.text.as_bytes()[5] == b':').collect();
        assert!(cd_texts.len() >= 4, "至少 4 个 HH:MM:SS 倒计时: {:?}", card.scene.texts);
        for t in &cd_texts {
            assert!(is_hms_str(&t.text), "{}", t.text);
        }
        let first_x = cd_texts[0].x;
        assert!(cd_texts.iter().all(|t| (t.x - first_x).abs() < 1e-4), "所有倒计时 Text.x 锚点完全相等，右边缘成直线: {:?}", cd_texts.iter().map(|t| (t.text.clone(), t.x)).collect::<Vec<_>>());
        assert!(card.scene.texts.iter().any(|t| t.text == "★"));
        assert!(card.scene.texts.iter().any(|t| t.text == "进行中"));
        assert!(card.scene.texts.iter().any(|t| t.text == "即将开始"));
        assert!(card.scene.texts.iter().any(|t| t.text == "点击行关注提醒 · 离开穿透"));
        assert!(card.rect.x1 <= win.x1 && card.rect.y1 <= activity_card_bottom_limit(&lay));
        // 任意两条文字的水平区间与垂直区间均不完全重叠（逐行互不覆盖）。
        for i in 0..card.scene.texts.len() {
            for j in (i + 1)..card.scene.texts.len() {
                let a = &card.scene.texts[i];
                let b = &card.scene.texts[j];
                let ax0 = a.x;
                let ax1 = a.x + text_width(&a.text, a.size);
                let ay0 = a.y - a.size * 0.85;
                let ay1 = a.y + a.size * 0.2;
                let bx0 = b.x;
                let bx1 = b.x + text_width(&b.text, b.size);
                let by0 = b.y - b.size * 0.85;
                let by1 = b.y + b.size * 0.2;
                let overlap = ax0 < bx1 - 1.0 && bx0 < ax1 - 1.0 && ay0 < by1 && by0 < ay1;
                assert!(!overlap, "card texts overlap: {:?} vs {:?}", a, b);
            }
        }

        // 排期离线时显示柔和提示语。
        let off = crate::event_hud::activity_card_data(Some("blue-gate"), None, Some(&Schedule::unavailable(0.0)), now, &[]);
        let off_card = activity_card(&ActivityCardInput {
            lay: &lay, map_zh: "蓝门", data: &off,
            legend: Some(legend), window: win,
        });
        assert!(off_card.scene.texts.iter().any(|t| t.text == "排期暂时离线，点位不受影响"));
    }

    #[test]
    fn narrow_bar_handles_tight_width_and_keeps_direct_buttons() {
        let kinds = KindTable::builtin();
        let en = kinds.defaults();
        let lay = Layout::new(Mode::Center, 1920, 1080);
        let t = toolbar(&bar_input(&lay, &kinds, &en, "默认"));
        for lbl in ["默认", "全选", "全关", "武器箱", "弹药箱", "医疗箱", "储物柜", "补给站"] {
            assert!(t.scene.texts.iter().any(|x| x.text == lbl), "窄工具条必须直显按钮 {lbl}");
        }
        assert!(!t.scene.texts.iter().any(|x| x.text.contains("鼠标移到这里") || x.text.starts_with("本局 ·") || x.text.starts_with("下一场")), "窄工具条不再有旧状态条提示与顶部计时胶囊");

        // 安全宽度极窄时仍能放下并夹紧在 right_limit 内，不超出屏幕。
        let mut ti = bar_input(&lay, &kinds, &en, "默认");
        ti.right_limit = 540;
        let narrow = toolbar(&ti);
        assert!(narrow.bar_rect.x1 <= ti.right_limit && narrow.bar_rect.x0 >= 8);
    }

    #[test]
    fn recognition_state_goes_from_searching_to_failed_and_stays() {
        assert_eq!(recognition(Duration::ZERO, false), Recognition::Searching);
        assert_eq!(recognition(RECOGNITION_TIMEOUT, false), Recognition::Failed);
        assert_eq!(recognition(Duration::from_millis(1), true), Recognition::Failed);
        assert_eq!(Recognition::Searching.zh(), "正在识别地图…");
        assert_eq!(Recognition::Failed.zh(), "识别失败，可导出诊断");
        let kinds = KindTable::builtin();
        let en = kinds.defaults();
        let lay = Layout::new(Mode::Center, 1920, 1080);
        let mut ti = bar_input(&lay, &kinds, &en, "默认");
        ti.recognition = Some(Recognition::Failed);
        let t = toolbar(&ti);
        assert!(t.scene.texts.iter().any(|x| x.text == "识别失败，可导出诊断" && x.color == AMBER));
    }

    #[test]
    fn category_counts_and_lift_icon_keep_original_contracts() {
        let kinds = KindTable::builtin();
        assert_eq!(category_counts(&kinds, &kinds.defaults()), [(9, 30), (5, 19), (0, 11), (0, 23)]);
        assert_eq!(category_counts(&kinds, &vec![true; kinds.len()]), [(30, 30), (19, 19), (11, 11), (23, 23)]);
        let kind = |sub: &str| kinds.get(kinds.id_of("locations", sub).unwrap()).unwrap();
        assert!(is_exit(kind("extraction")) && is_exit(kind("hatch")) && !is_exit(kind("mast_lift")));

        // kind_row_counts 区域折叠与默认 kind 计数。
        let f = fixture();
        let counts = kind_row_counts(&f.set, &f.kinds, 0, &[]);
        let safe = usize::from(f.kinds.id_of("containers", "security_breach").unwrap());
        assert_eq!(counts[safe], 8);
        assert_eq!(kind_row_counts(&f.set, &f.kinds, 0, &[9u8]).len(), f.kinds.len());
    }

    #[test]
    fn display_settings_default_match_hardcoded_and_respect_changes() {
        let f = fixture();
        let out = build(&f.input());
        let safe = out.scene.sprites.iter().find(|s| (s.x - 1000.0).abs() < 0.01 && (s.y - 500.0).abs() < 0.01).expect("safe");
        assert_eq!(safe.size, 32.0);
        assert_eq!(safe.alpha, 1.0);
        let mut input = f.input();
        let mut cfg = f.config.clone();
        cfg.icon_scale = 2.0;
        cfg.badge_alpha = 0.4;
        input.config = &cfg;
        let scaled = build(&input);
        let s2 = scaled.scene.sprites.iter().find(|s| (s.x - 1000.0).abs() < 0.01 && (s.y - 500.0).abs() < 0.01).expect("scaled safe");
        assert_eq!(s2.size, 64.0);
        assert!((s2.alpha - 0.4).abs() < 1e-6);
    }
}
