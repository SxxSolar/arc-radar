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
/// 未选中控件的文字颜色。
const MUTED: [u8; 3] = [158, 166, 181];
/// 当前地图模式自带点位使用的琥珀色。
const AMBER: [u8; 3] = [249, 196, 23];
/// 徽标的不透明度（配置的默认值），以及鼠标悬停其上时的不透明度上限：它会给玩家正指着的目标
/// 让路而淡出。配置把不透明度调低之后，悬停仍然是两者中更淡的那个。
#[cfg(test)]
pub const BADGE_ALPHA: f32 = 1.0;
pub const BADGE_HOVER_ALPHA: f32 = 0.30;
/// 鼠标离点位中心多远算悬停，单位为参考像素：徽标半径再加四个像素。
const HOVER_PAD: f64 = 4.0;
/// 数量数字所在的圆点及其边距，单位为参考像素。
const COUNT_DOT: f64 = 9.0;
const COUNT_PAD: f64 = 1.5;
const COUNT_TEXT: f64 = 7.5;
/// 数量圆点位于徽标尺寸的什么比例处：它的右下边缘。
const COUNT_AT: f32 = 0.40;
const EVENT_LINE: f64 = 20.0;
const TEXT_SIZE: f64 = 12.0;
const TIP_LINE: f64 = 16.0;
const TIP_PAD: f64 = 6.0;
const MAX_EVENT_LINES: usize = 3;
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
    pub schedule: Option<&'a Schedule>,
    /// 判定排期所用的时钟，单位为毫秒。
    pub now_ms: i64,
    pub show_markers: bool,
    pub show_panel: bool,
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

/// 把 `text` 截断到 `max` 像素并加省略号。
fn fit(text: &str, size: f32, max: f32) -> String {
    if text_width(text, size) <= max {
        return text.to_string();
    }
    let budget = max - char_width('…', size);
    let mut out = String::new();
    let mut used = 0.0;
    for c in text.chars() {
        let w = char_width(c, size);
        if used + w > budget {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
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

/// 事件面板：按官方排期显示这张地图上正在进行什么、接下来开始什么。
fn event_panel(input: &SceneInput<'_>) -> Option<(Box, Vec<Text>)> {
    let schedule = input.schedule?;
    let scale = input.lay.scale;
    let window = input.panels.window;

    let mut lines: Vec<String> = vec!["事件（按排期）".to_string()];
    for e in schedule.active(input.map, input.now_ms) {
        if lines.len() > MAX_EVENT_LINES {
            break;
        }
        lines.push(if e.manual {
            format!("{} · 手动", e.cn_name)
        } else {
            format!("{} · 进行中 · 剩 {}", e.cn_name, hms(e.end_ms - input.now_ms))
        });
    }
    for e in schedule.upcoming(input.map, input.now_ms) {
        if lines.len() > MAX_EVENT_LINES {
            break;
        }
        lines.push(format!("{} · {} 后开始", e.cn_name, hms(e.start_ms - input.now_ms)));
    }
    // 排期在这张地图上什么都没列出，那就没有可说的，所以不给面板。投票期或数据源不可达则不同：
    // 面板会说明为什么没有事件。
    if lines.len() == 1 && schedule.state() == Source::Schedule {
        return None;
    }
    if lines.len() == 1 {
        lines.push(schedule.message().to_string());
    }

    let line = EVENT_LINE * scale;
    let size = (TEXT_SIZE * scale) as f32;
    let pad = 6.0 * scale as f32;
    let (x0, x1, y0) = match input.panels.legend {
        // 放在图例自己的那一列的最下方：地图顶部是玩家看自己位置的地方，面板放在那里还会遮住
        // 下面的点位。这一列从面板检测器读取的那条带子（图标列及其留白）右侧开始，所以面板不会
        // 改变下一帧图例测量看到的内容。
        Some(legend) => {
            let x0 = input.lay.x(panels::ICON_X1) + 4.0;
            let x1 = window.x1 as f64 - 8.0;
            let y1 = window.y1 as f64 - 6.0 * scale;
            // 不能压到图例自己的行上：够到面板位置时少显示几行，连标题加一行都放不下时干脆不显示。
            let room = ((y1 - legend.bottom as f64 - 12.0 * scale) / line).floor().max(0.0) as usize;
            if room < 2 {
                return None;
            }
            lines.truncate(room);
            (x0, x1, y1 - lines.len() as f64 * line)
        }
        // 没有图例可依附：放在本该有图例的位置左侧、地图顶部。
        None => {
            let centre = (window.x0 + window.x1) as f64 / 2.0;
            let x1 = (centre + 200.0 * scale).min(gate::crop_rect(input.lay).x0 as f64 - 8.0);
            ((x1 - 400.0 * scale).max(0.0), x1, window.y0 as f64 + 6.0 * scale)
        }
    };
    if x1 - x0 < 120.0 * scale {
        return None;
    }
    let (x0, x1) = (x0 as f32, x1 as f32);
    let y1 = y0 + lines.len() as f64 * line;
    let max = x1 - x0 - 2.0 * pad;
    let texts = lines
        .iter()
        .enumerate()
        .map(|(i, text)| Text {
            x: x0 + pad,
            y: (y0 + i as f64 * line) as f32 + 2.0 * scale as f32,
            size,
            color: WHITE,
            bold: i == 0,
            text: fit(text, size, max),
        })
        .collect();
    Some((
        Box {
            x0,
            y0: y0 as f32,
            x1,
            y1: y1 as f32,
        },
        texts,
    ))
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

    let mut lines = vec![kind.zh.clone()];
    let name = set.name(row);
    if !name.is_empty() {
        lines.push(name.to_string());
    }
    if let Some(loot) = set.loot(row) {
        lines.push(format!("战利品：{loot}"));
    }
    // 与画在地图上的口径一致：只在某个事件期间存在的种类按该事件的位判定。
    if let Some(mask) = markers::event_mask(row, kind, events::event_bits(input.map)) {
        lines.push(event_text(mask, input.map));
    }
    // 区域是一个物件，它的候选位置是同一个东西可能出现的几个地方，不是几个东西：写「候选位置」，
    // 不写「点位」。非区域单元则是同种类的几个独立物件。
    if cell.count > 1 {
        if cell.zone.is_some() {
            lines.push(format!("{count} 个候选位置", count = cell.count));
        } else {
            lines.push(format!("共 {} 个点位", cell.count));
        }
    }
    // 被这个徽标挡住的别的东西：别的区域、别的种类的行。数字不把它们算进去（混在一起的
    // 总数没有意义），但它们确实在这里，不写出来玩家无从知道徽标后面还有东西。
    if cell.others > 0 {
        lines.push(format!("同格另有 {} 个其他标记", cell.others));
    }

    let size = TEXT_SIZE as f32 * scale;
    let line = TIP_LINE as f32 * scale;
    let pad = TIP_PAD as f32 * scale;
    let w = lines.iter().map(|l| text_width(l, size)).fold(0.0f32, f32::max) + 2.0 * pad;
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
        .map(|(i, text)| Text {
            x: b.x0 + pad,
            y: b.y0 + pad + i as f32 * line,
            size,
            color: WHITE,
            bold: i == 0,
            text: text.clone(),
        })
        .collect();
    Some((b, texts))
}

/// 构建一帧的场景。
pub fn build(input: &SceneInput<'_>) -> SceneOutput {
    let mut out = SceneOutput::default();
    let scale = input.lay.scale;
    let window = input.panels.window;
    let masks = input.panels.masks(scale);
    // 配置的图标大小与不透明度。默认值（1.0 / 1.0）就是内置尺寸与内置不透明度：这一帧
    // 算出来的每一个数都与这两个键出现之前逐位相同。
    let icon_scale = input.config.icon_scale;
    let badge_alpha = input.config.badge_alpha as f32;
    // 图例的标题带、图标列和字形条带由判定器和面板检测器从屏幕上读取。徽标会碰到它们的点位
    // 不绘制：否则会改变下一帧判定器读到的内容（参见 `panels::keepout`）。
    let reach = ref_px(reach_for(icon_scale), scale);
    let keepout: Vec<Rect> = panels::keepout(input.lay)
        .iter()
        .map(|r| Rect::new(r.x0 - reach, r.y0 - reach, r.x1 + reach, r.y1 + reach))
        .collect();
    // 会伸到工具栏下方的徽标不绘制：工具栏的窗口在点位层之上，工具栏会把徽标切成两半。
    let bar = toolbar_rect(input.lay);
    let bar_reach = reach as f64;

    // 先放面板：面板下方不绘制点位。
    let mut boxes: Vec<Box> = Vec::new();
    let mut texts: Vec<Text> = Vec::new();
    let mut panel_rects: Vec<Rect> = Vec::new();
    if input.show_panel {
        if let Some((b, lines)) = event_panel(input) {
            panel_rects.push(b.rect());
            boxes.push(b);
            texts.extend(lines);
        }
    }

    // 点位：筛选、投影一次，每个屏幕格子一个。
    let mut cells: Vec<markers::Cell> = Vec::new();
    if input.show_markers {
        if let Some(set) = input.set {
            let picked = markers::select(
                set,
                input.kinds,
                input.layer,
                input.enabled,
                input.explicit,
                input.active_bits,
                &mut out.unknown_bits,
            );
            let rows = &picked.rows;
            out.selected = rows.len();
            out.mode_specific = picked.mode_specific;
            out.mode_total = picked.mode_total;
            let mut dense = vec![(f32::NAN, f32::NAN); set.rows.len()];
            // 按行索引记录每一行是否是当前地图模式自带的点位。
            let mut mode = vec![false; set.rows.len()];
            let mut screen: Vec<(f32, f32)> = Vec::with_capacity(rows.len());
            markers::project(set, input.geo, input.transform, &rows, &mut screen);
            for (i, p) in rows.iter().zip(&screen) {
                dense[*i as usize] = *p;
            }
            for (&i, &own) in rows.iter().zip(&picked.own) {
                mode[i as usize] = own;
            }
            // 点位是以其中心为圆心的徽标，带它的环和数量圆点。仅仅中心不在面板内还不够：徽标会
            // 盖住面板边缘。它的任何部分都不得伸到游戏的图例或任务面板上，也不得伸到叠加层自己的
            // 事件面板上。
            let footprint = |x: f32, y: f32| {
                Rect::new(
                    (x - reach as f32).floor() as i32,
                    (y - reach as f32).floor() as i32,
                    (x + reach as f32).ceil() as i32,
                    (y + reach as f32).ceil() as i32,
                )
            };
            let visible = |cell: &markers::Cell| {
                let (x, y) = (cell.x, cell.y);
                let rect = footprint(x, y);
                window.contains_point(x as f64, y as f64)
                    && !(y as f64 - bar_reach < bar.y1 as f64
                        && x as f64 > bar.x0 as f64 - bar_reach
                        && (x as f64) < bar.x1 as f64 + bar_reach)
                    && !masks.iter().any(|m| !rect.intersect(m).is_empty())
                    && !panel_rects.iter().any(|m| !rect.intersect(m).is_empty())
                    && !keepout.iter().any(|k| k.contains_point(x as f64, y as f64))
            };
            let decimated = markers::decimate(
                set,
                input.kinds,
                &dense,
                &mode,
                &visible,
                // 抽稀网格随图标一起缩放：格子是「一个徽标的地盘」，徽标变大而格子不变就会
                // 让邻居互相压住。
                input.config.cell * icon_scale * scale,
                (input.transform.tx, input.transform.ty),
                input.config.max_markers,
            );
            cells = decimated.cells;
            out.dropped = decimated.dropped;
        }
    }
    out.drawn = cells.len();

    // 鼠标所在的那个点位：距离在其半径加几个参考像素之内，有多个够得着时取最近的一个。它会
    // 淡出让路，提示框会写明它的名称。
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

    // 场景按绘制顺序列出精灵：徽标按优先级排列，这样更重要的点位会画在不那么重要的邻居之上，
    // 然后所有数量圆点都画在它们上面——圆点压在邻居徽标下面会遮住它带的数字。
    let mut sprites: Vec<Sprite> = Vec::with_capacity(cells.len() + 1);
    let mut counts: Vec<Text> = Vec::new();
    let mut dots: Vec<Sprite> = Vec::new();
    for (i, cell) in cells.iter().enumerate() {
        let Some(kind) = input.kinds.get(cell.kind) else { continue };
        let size = (badge_size(kind, icon_scale) * scale) as f32;
        // 悬停的那个仍然让路：它取配置的不透明度与悬停不透明度中更淡的一个。
        let alpha = if hovered == Some(i) { BADGE_HOVER_ALPHA.min(badge_alpha) } else { badge_alpha };
        sprites.push(Sprite {
            x: cell.x,
            y: cell.y,
            size,
            icon: icons::for_kind(&kind.category, &kind.subcategory),
            shape: if is_exit(kind) { Shape::Tile } else { Shape::Disc },
            color: kind.color,
            // 出口带一圈自己绿色的细环（游戏图例里撤离点显示为白色方块），而装有当前地图模式
            // 自带点位的格子则改戴该模式的琥珀色环。
            ring: if cell.mode {
                Some(AMBER)
            } else if is_exit(kind) {
                Some(kind.color)
            } else {
                None
            },
            alpha,
        });
        // 区域不戴数量圆点：区域是一个物件，它的候选位置是同一个东西可能出现的几个地方，画一个
        // 图标就是它该有的样子；候选位置数写在提示框里。非区域单元里的同种类行才是几个独立
        // 物件，数字说的是「这里有几个」。
        if cell.count > 1 && cell.zone.is_none() {
            // 数量数字放在徽标右下角的圆点上，圆点宽度按数字所需而定。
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
    sprites.extend(dots);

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
        panels: boxes.iter().map(|b| panel_of(b, 0.90, scale as f32)).collect(),
        // 范围圈不再画：没有一个来源能说「这就是刷新范围」，理由写在
        // `arcradar_core::zones` 的模块文档里。刷新区域仍然把它的候选位置归并成中心一个标记，
        // 候选位置数写在提示框里。
        strokes: Vec::new(),
        sprites,
        texts: {
            counts.extend(texts);
            counts
        },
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
/// 宽度按「模式名 + 标签 + 六个筛选胶囊 + 两个显示设置控件 + 预设名」都放得下取的：
/// 2026-12-27 从 760 加宽到 940，给两个显示设置控件腾出位置，模式区块的可用宽度不减少。
pub const TOOLBAR_Y0: f64 = 40.0;
pub const TOOLBAR_Y1: f64 = 70.0;
pub const TOOLBAR_W: f64 = 940.0;

/// 工具栏矩形，单位为显示器像素。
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

/// 工具栏按其筛选的四个资源类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Containers,
    Locations,
    Nature,
    Events,
}

impl Category {
    pub const ALL: [Category; 4] = [Self::Containers, Self::Locations, Self::Nature, Self::Events];

    /// 种类表中的类别名。
    pub fn key(self) -> &'static str {
        match self {
            Self::Containers => "containers",
            Self::Locations => "locations",
            Self::Nature => "nature",
            Self::Events => "events",
        }
    }

    /// 类别在界面上的名字。2026-12-27：第四个类别从「活动物件」改叫「事件」——用户看到的是
    /// 「事件」，而它在数据里叫 `events`。
    pub fn zh(self) -> &'static str {
        match self {
            Self::Containers => "容器",
            Self::Locations => "地点",
            Self::Nature => "自然物",
            Self::Events => "事件",
        }
    }

    /// 类别胶囊的图标。
    pub fn icon(self) -> u16 {
        icons::for_category(self.key())
    }
}

/// 点击工具栏控件所触发的动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarAction {
    /// 在本次地图会话中打开或关闭该类别下的所有种类。
    Category(Category),
    /// 在本次地图会话中打开所有种类。
    All,
    /// 丢弃本次会话的开关设置：恢复为配置的预设。
    Default,
    /// 图标大小换到下一档（到最大一档后回到最小一档）。
    IconScale,
    /// 徽标不透明度换到下一档（到最浓的一档后回到最淡一档）。
    BadgeAlpha,
}

/// 地图打开而尚未锁定任何参考图时，工具栏上显示的识别状态。
///
/// 这段时间地图上一个点位都没有，所以状态不能只留在托盘提示里：全屏游戏下看不见托盘。
/// 状态由 [`recognition`] 从纯数据判定，两种状态之间只朝一个方向走（识别中 → 失败），
/// 所以它不会在两个文案之间来回跳。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recognition {
    /// 门控已成立，正在找参考图。
    Searching,
    /// 一轮扫描把所有参考图都试过而无一匹配，或找得太久：这次识别失败。
    Failed,
}

/// 找了这么久仍未锁定，就算识别失败。冷启动锁定实测 1.2–4.3 s，一轮完整的扫描（二十张
/// 参考图，每帧探测一张）在慢机器上要几秒，所以这个门限远在正常锁定之上，不会把一次正常的
/// 慢锁定误报成失败；真的等到这一步还没有点位，如实说失败才是对的。
pub const RECOGNITION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// 门控成立而尚未锁定时显示什么：`swept` 为真表示引擎已经把所有参考图都试过一遍而无一
/// 匹配，`elapsed` 是自地图打开起过去了多久。
pub fn recognition(elapsed: std::time::Duration, swept: bool) -> Recognition {
    if swept || elapsed >= RECOGNITION_TIMEOUT {
        Recognition::Failed
    } else {
        Recognition::Searching
    }
}

impl Recognition {
    /// 工具栏上显示的文案。
    pub fn zh(self) -> &'static str {
        match self {
            Self::Searching => "正在识别地图…",
            Self::Failed => "识别失败，可导出诊断",
        }
    }

    fn color(self) -> [u8; 3] {
        match self {
            Self::Searching => WHITE,
            Self::Failed => AMBER,
        }
    }
}

/// 百分比文本：`1.0` → `"100%"`。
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

/// 当前地图模式及其自带内容，供工具栏使用：模式名称、旁边的标签，以及该标签是否宣告模式自带
/// 的点位（用琥珀色绘制）。
///
/// 模式就是排期中这张地图上正在进行的事件；`own` 是这些进行中的事件本身放到地图上的行数。
/// 排期不可达时如实说明。
#[cfg(test)]
pub fn mode_tag(map: &str, schedule: Option<&Schedule>, now_ms: i64, own: usize) -> (String, String, bool) {
    mode_tag_named(None, map, schedule, now_ms, own)
}

/// 带图例事件行上读到的名称（`seen`）的 [`mode_tag`]：那才是本次对局实际发生的事件，而排期
/// 是轮换列表，可能列出的是另一个（2026-12-13）。有了名称之后，排期状态不再决定标签——模式
/// 已经从画面得知；仍然需要测量的只是它自带了多少点位。
pub fn mode_tag_named(
    seen: Option<&str>,
    map: &str,
    schedule: Option<&Schedule>,
    now_ms: i64,
    own: usize,
) -> (String, String, bool) {
    let live = schedule.map(|s| s.active(map, now_ms)).unwrap_or_default();
    let name = seen
        .map(str::to_string)
        .or_else(|| live.first().map(|e| e.cn_name.clone()))
        .unwrap_or_else(|| "常驻".to_string());
    // 排期不可达时如实说明，不论配置的事件额外加了什么。
    if seen.is_none() && schedule.is_none_or(|s| s.state() == Source::Unavailable) {
        return (name, "排期不可用".to_string(), false);
    }
    if own > 0 {
        (name, format!("专属点位 {own} 个"), true)
    } else {
        (name, "无专属点位".to_string(), false)
    }
}

/// 工具栏显示的全部内容。
pub struct ToolbarInput<'a> {
    pub lay: &'a Layout,
    /// 当前地图模式（参见 [`mode_tag`]）。
    pub mode: &'a str,
    pub status: &'a str,
    /// 该模式是否有自带点位。
    pub own: bool,
    /// 各类别已启用的种类数与种类总数。
    pub categories: [(usize, usize); 4],
    /// 当前生效的预设，或代表「无」的内容。
    pub preset: &'a str,
    /// 当前的图标大小倍数与徽标不透明度：两个显示设置控件把它们显示出来。
    pub icon_scale: f64,
    pub badge_alpha: f64,
    /// 地图打开时的识别状态：已锁定为 `None`（工具栏显示模式），否则是识别中或失败。
    /// 地图没有打开时工具栏不画，这一项不读。
    pub recognition: Option<Recognition>,
}

struct Item {
    rect: Rect,
    action: ToolbarAction,
}

/// 为一帧构建出的工具栏：它在哪里、显示什么、各控件在哪里。
pub struct Toolbar {
    pub rect: Rect,
    pub scene: Scene,
    items: Vec<Item>,
}

impl Toolbar {
    /// 以目标输出像素给出的某个点下方的控件。点在工具栏自己的背景上时为 `None`：这种点击由
    /// 工具栏吞掉，不做任何事。
    pub fn hit(&self, x: i32, y: i32) -> Option<ToolbarAction> {
        self.items
            .iter()
            .find(|i| i.rect.contains_point(x as f64, y as f64))
            .map(|i| i.action)
    }

    /// 某个控件的中心，单位为目标输出的像素。
    pub fn centre(&self, action: ToolbarAction) -> Option<(i32, i32)> {
        self.items
            .iter()
            .find(|i| i.action == action)
            .map(|i| ((i.rect.x0 + i.rect.x1) / 2, (i.rect.y0 + i.rect.y1) / 2))
    }

    /// 每个控件及其中心，单位为目标输出的像素：用于写一条说明各控件最终位置的日志。
    pub fn controls(&self) -> Vec<(ToolbarAction, (i32, i32))> {
        self.items
            .iter()
            .map(|i| (i.action, ((i.rect.x0 + i.rect.x1) / 2, (i.rect.y0 + i.rect.y1) / 2)))
            .collect()
    }
}

/// 配置与任何预设都不匹配时，用它代替预设名。
pub const PRESET_CUSTOM: &str = "自定";

#[derive(Clone, Copy)]
enum PillStyle {
    /// 至少有一个种类打开的类别：白色描边、白色文字（同游戏的标签页）。
    On,
    /// 没有任何种类打开的类别：灰色文字、无描边。
    Off,
    /// 「全部」/「默认」：是按钮而非开关，淡描边加白色文字。
    Button,
}

struct Pill<'a> {
    label: &'a str,
    count: Option<(usize, usize)>,
    /// 标签右侧的说明文字：显示设置控件用它显示当前值。
    note: Option<String>,
    icon: Option<u16>,
    action: ToolbarAction,
    style: PillStyle,
}

/// 胶囊的几何尺寸，单位为参考像素：胶囊高度与游戏的标签页一致。
const PILL_H: f32 = 22.0;
const PILL_PAD: f32 = 8.0;
const PILL_GAP: f32 = 4.0;
const PILL_GLYPH: f32 = 10.0;
const PILL_TEXT: f32 = 11.0;
const PILL_COUNT: f32 = 10.0;
/// 两个胶囊之间的间距，单位为参考像素。
const PILL_STEP: f32 = 6.0;
/// 工具栏的内部两侧留白，以及它三个区块之间的间距，单位为参考像素。
const BAR_PAD: f32 = 12.0;
const BAR_GAP: f32 = 16.0;
/// 预设名截断到这个宽度，单位为参考像素。
const PRESET_MAX: f32 = 60.0;

fn count_text((on, total): (usize, usize)) -> String {
    format!("{on}/{total}")
}

/// 胶囊的宽度，单位为显示器像素。
fn pill_width(p: &Pill<'_>, s: f32) -> f32 {
    let mut w = 2.0 * PILL_PAD * s + text_width(p.label, PILL_TEXT * s);
    if p.icon.is_some() {
        w += (PILL_GLYPH + PILL_GAP) * s;
    }
    if let Some(c) = p.count {
        w += PILL_GAP * s + text_width(&count_text(c), PILL_COUNT * s);
    }
    if let Some(n) = &p.note {
        w += PILL_GAP * s + text_width(n, PILL_COUNT * s);
    }
    w
}

/// 绘制一个左边缘位于 `x` 的胶囊，返回它的右边缘。单位为显示器像素。
fn draw_pill(scene: &mut Scene, items: &mut Vec<Item>, x: f32, mid: f32, s: f32, p: &Pill<'_>) -> f32 {
    let w = pill_width(p, s);
    let top = mid - PILL_H * s / 2.0;
    let color = match p.style {
        PillStyle::Off => MUTED,
        _ => WHITE,
    };
    if let Some((width, alpha)) = match p.style {
        PillStyle::On => Some((1.25 * s, 0.95)),
        PillStyle::Button => Some((s.max(1.0), 0.30)),
        PillStyle::Off => None,
    } {
        // 描边以其矩形为中心，所以向内收半个线宽。
        let o = width / 2.0;
        scene.strokes.push(Stroke {
            x0: x + o,
            y0: top + o,
            x1: x + w - o,
            y1: top + PILL_H * s - o,
            radius: PILL_H * s / 2.0 - o,
            color: WHITE,
            alpha,
            width,
        });
    }
    let mut tx = x + PILL_PAD * s;
    if let Some(icon) = p.icon {
        scene.sprites.push(Sprite {
            x: tx + PILL_GLYPH * s / 2.0,
            y: mid,
            size: PILL_GLYPH * s,
            icon,
            shape: Shape::Bare,
            color,
            ring: None,
            alpha: 1.0,
        });
        tx += (PILL_GLYPH + PILL_GAP) * s;
    }
    let label_w = text_width(p.label, PILL_TEXT * s);
    scene.texts.push(Text {
        x: tx,
        y: mid - 0.65 * PILL_TEXT * s,
        size: PILL_TEXT * s,
        color,
        bold: false,
        text: p.label.to_string(),
    });
    if let Some(c) = p.count {
        scene.texts.push(Text {
            x: tx + label_w + PILL_GAP * s,
            y: mid - 0.65 * PILL_COUNT * s,
            size: PILL_COUNT * s,
            color,
            bold: false,
            text: count_text(c),
        });
    }
    if let Some(n) = &p.note {
        scene.texts.push(Text {
            x: tx + label_w + PILL_GAP * s,
            y: mid - 0.65 * PILL_COUNT * s,
            size: PILL_COUNT * s,
            color,
            bold: false,
            text: n.clone(),
        });
    }
    items.push(Item {
        rect: Rect::new(
            x.floor() as i32,
            top.floor() as i32,
            (x + w).ceil() as i32,
            (top + PILL_H * s).ceil() as i32,
        ),
        action: p.action,
    });
    x + w
}

/// 为一帧构建工具栏。相同输入总是得到相同的工具栏。
pub fn toolbar(input: &ToolbarInput<'_>) -> Toolbar {
    let s = input.lay.scale as f32;
    let rect = toolbar_rect(input.lay);
    let (x0, y0, x1, y1) = (rect.x0 as f32, rect.y0 as f32, rect.x1 as f32, rect.y1 as f32);
    let mid = (y0 + y1) / 2.0;
    let hair = s.max(1.0);
    let radius = 4.5 * s;
    let mut scene = Scene {
        panels: vec![Panel {
            x0,
            y0,
            x1,
            y1,
            radius,
            color: PANEL_BG,
            alpha: 0.92,
        }],
        // 描边以其矩形为中心，所以向内收半个线宽以留在窗口内，而窗口正好就是工具栏本身。
        strokes: vec![Stroke {
            x0: x0 + hair / 2.0,
            y0: y0 + hair / 2.0,
            x1: x1 - hair / 2.0,
            y1: y1 - hair / 2.0,
            radius: (radius - hair / 2.0).max(0.0),
            color: WHITE,
            alpha: 0.10,
            width: hair,
        }],
        ..Scene::default()
    };
    let mut items: Vec<Item> = Vec::new();

    // 三个区块：左边是模式，其后是胶囊，预设靠右边缘。胶囊和预设各有自己的宽度；模式区块拿
    // 剩下的空间，文字按它截断，这样无论事件名多长，三者都不会重叠。
    let mut pills: Vec<Pill<'_>> = Category::ALL
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let (on, total) = input.categories[i];
            Pill {
                label: c.zh(),
                count: Some((on, total)),
                note: None,
                icon: Some(c.icon()),
                action: ToolbarAction::Category(*c),
                style: if on > 0 { PillStyle::On } else { PillStyle::Off },
            }
        })
        .collect();
    for (label, action) in [("全部", ToolbarAction::All), ("默认", ToolbarAction::Default)] {
        pills.push(Pill {
            label,
            count: None,
            note: None,
            icon: None,
            action,
            style: PillStyle::Button,
        });
    }
    // 显示设置：图标大小与不透明度在地图里就能调，每点一次换一档，当前值写在控件上。
    let scale_note = scale_text(input.icon_scale);
    let alpha_note = percent(input.badge_alpha);
    for (label, note, action) in [
        ("大小", scale_note.as_str(), ToolbarAction::IconScale),
        ("不透明", alpha_note.as_str(), ToolbarAction::BadgeAlpha),
    ] {
        pills.push(Pill {
            label,
            count: None,
            note: Some(note.to_string()),
            icon: None,
            action,
            style: PillStyle::Button,
        });
    }
    let pills_w: f32 = pills.iter().map(|p| pill_width(p, s) + PILL_STEP * s).sum();

    let (name_size, label_size) = (11.0 * s, 10.0 * s);
    let name = fit(input.preset, name_size, PRESET_MAX * s);
    let name_w = text_width(&name, name_size);
    let preset_w = text_width("预设", label_size) + 4.0 * s + name_w;

    let inner = (x1 - x0) - 2.0 * BAR_PAD * s;
    let free = (inner - pills_w - preset_w - 2.0 * BAR_GAP * s).max(0.0);
    let (mode_size, status_size, mode_gap) = (12.0 * s, 10.0 * s, 8.0 * s);
    let mut x = x0 + BAR_PAD * s;
    if let Some(state) = input.recognition {
        // 还没锁定：左边只说识别状态，不显示模式与标签 —— 模式要等锁定之后才说得出口。
        // 状态文案是固定的，所以整句保留，不截断。
        let status = state.zh();
        scene.texts.push(Text {
            x,
            y: mid - 0.65 * mode_size,
            size: mode_size,
            color: state.color(),
            bold: true,
            text: status.to_string(),
        });
        x += text_width(status, mode_size) + BAR_GAP * s;
    } else {
        // 标签只有三种固定文案，保留完整宽度；会被截断的是可能很长的事件名。
        let status_w = text_width(input.status, status_size).min((free - mode_gap).max(0.0));
        let mode_w = (free - mode_gap - status_w).max(0.0);
        let mode = fit(input.mode, mode_size, mode_w);
        let status = fit(input.status, status_size, status_w);
        scene.texts.push(Text {
            x,
            y: mid - 0.65 * mode_size,
            size: mode_size,
            color: WHITE,
            bold: true,
            text: mode.clone(),
        });
        x += text_width(&mode, mode_size) + mode_gap;
        scene.texts.push(Text {
            x,
            y: mid - 0.65 * status_size,
            size: status_size,
            color: if input.own { AMBER } else { MUTED },
            bold: false,
            text: status.clone(),
        });
        x += text_width(&status, status_size) + BAR_GAP * s;
    }

    for p in &pills {
        x = draw_pill(&mut scene, &mut items, x, mid, s, p) + PILL_STEP * s;
    }

    let right = x1 - BAR_PAD * s;
    scene.texts.push(Text {
        x: right - name_w,
        y: mid - 0.65 * name_size,
        size: name_size,
        color: WHITE,
        bold: false,
        text: name,
    });
    scene.texts.push(Text {
        x: right - preset_w,
        y: mid - 0.65 * label_size,
        size: label_size,
        color: MUTED,
        bold: false,
        text: "预设".to_string(),
    });

    Toolbar { rect, scene, items }
}

/// 去掉小数点后的零：`1.0` → `"1"`、`1.25` → `"1.25"`。
fn trim_float(v: f64) -> String {
    let s = format!("{v:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_string()
}

/// 图标大小的文本：`1.0` → `"1×"`、`1.25` → `"1.25×"`。
pub fn scale_text(v: f64) -> String {
    format!("{}×", trim_float(v))
}

/// 工具栏下方的类别选择器：某个类别下的各个种类，每一项都是本次地图会话的一个开关。
///
/// 光靠工具栏只有四个整类别开关（外加 全部 / 默认）；用户觉得粒度太粗（2026-12-15）：选择器
/// 列出该类别下的单个种类，每点一次切换一个。它在工具栏下方有自己的窗口，所以工具栏的固定
/// 布局保持原样。
///
/// 每一项画的就是它在地图上的样子：种类自己的图标、徽标的颜色、中文名，以及这个图层上
/// 当前有多少点位属于它。83 个种类、31 个暂译名的场景下，用户靠图标认种类，而不是靠读字。
pub struct KindListInput<'a> {
    pub lay: &'a Layout,
    pub category: Category,
    pub kinds: &'a KindTable,
    pub enabled: &'a [bool],
    /// 按种类 id 索引：当前图层上属于该种类的行数，不论它是否打开。
    /// 没有点位数据时为 `None`，此时不显示计数。
    pub counts: Option<&'a [u32]>,
    /// 按种类 id 索引：每个种类涉及哪些事件、各带多少点（[`markers::kind_events`]）。
    /// 没有点位数据时为 `None`，此时不标事件，也不给事件一览。
    pub events: Option<&'a markers::KindEvents>,
    /// 地图 id：事件一览用它查本图的事件位表。
    pub map: &'a str,
    /// 进行中的事件位（与画在地图上的口径一致）。
    pub active_bits: &'a [u8],
    /// 事件排期；没有时事件一览只说「进行中 / 未进行中」。
    pub schedule: Option<&'a Schedule>,
    /// 判定排期所用的时钟，单位为毫秒。
    pub now_ms: i64,
}

/// 这个图层上每个种类当前有多少点位，按种类 id 索引（[`KindListInput::counts`]）。
///
/// 「当前」与画在地图上的口径一致：图层、批量标记开关与进行中的事件都按 [`markers::select`]
/// 的规则筛；只有种类自己的开关不筛 —— 选择器要回答的是「打开它会出现多少个」。
///
/// 区域按区域计：一个区域是一个物件，它的几个候选位置不是几个物件；只看行数的话，刷新区域
/// 会把「一个东西」说成「几十个」。一个区域里若有多个种类（宿主与寄居的种类），每个种类各记
/// 一次：打开其中任何一个，这一个区域都会出现。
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

/// 点击选择器所触发的动作：打开或关闭某一个种类，或打开或关闭整个类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KindListHit {
    Kind(u16),
    AllOn,
    AllOff,
    /// 事件一览里的一行：只打开该事件带来的那些种类。
    Event(&'static str),
}

/// 事件一览里一个事件在本图层上带来的东西。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventLine {
    /// 事件规范名（[`events::event_bits`] 的键）。
    pub name: &'static str,
    /// 界面显示的名字：事件显示名；事件位表里有、但排期从未发来过离线名的如实写规范名。
    pub display: String,
    /// 本图层上该事件带来的东西：种类 id、种类名、该事件带来的点数（只在事件期间存在）。
    /// 事件专属的种类排在前面，其余按点数从多到少。
    pub kinds: Vec<(u16, String, u32)>,
    /// 该事件带来的点位现在是否画在地图上：它的事件位在进行中的事件位里。
    pub live: bool,
    /// 排期对这个事件说了什么。
    pub scheduled: EventState,
}

/// 排期对某个事件说了什么。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventState {
    /// 排期没有提到这个事件（排期不可用、投票中，或这张图这一轮没有它）。
    Unknown,
    /// 排期说它正在进行，还剩 `left_ms`。
    Live { left_ms: i64 },
    /// 排期说它还没开始，`in_ms` 后开始。
    Upcoming { in_ms: i64 },
}

/// 本图层上的事件一览：每个带来东西的事件一行（[`EventLine`]），按事件位表的顺序。
/// 本图层没有任何事件带来的点位时为空。
pub fn event_lines(
    map: &str,
    kinds: &KindTable,
    events_of_kind: &markers::KindEvents,
    active_bits: &[u8],
    schedule: Option<&Schedule>,
    now_ms: i64,
) -> Vec<EventLine> {
    let mut out: Vec<EventLine> = Vec::new();
    for &(name, bit) in events::event_bits(map) {
        let mut lines: Vec<(u16, String, u32)> = Vec::new();
        for (id, own) in events_of_kind.iter().enumerate() {
            let Some(found) = own.events().iter().find(|e| e.event == name) else { continue };
            let Some(kind) = kinds.get(id as u16) else { continue };
            lines.push((id as u16, kind.zh.clone(), found.points));
        }
        if lines.is_empty() {
            continue;
        }
        // 事件专属的种类排前面（它们整类都是这个事件带来的），其余按点数从多到少。
        lines.sort_by(|a, b| {
            let exclusive = |id: u16| events_of_kind.iter().nth(usize::from(id)).is_some_and(markers::KindEventsOf::exclusive);
            exclusive(b.0).cmp(&exclusive(a.0)).then(b.2.cmp(&a.2)).then(a.0.cmp(&b.0))
        });
        let live = active_bits.contains(&bit);
        let scheduled = schedule.map_or(EventState::Unknown, |s| {
            let on_map = |e: &events::Event| e.name == name && e.map == map && !e.manual;
            if let Some(e) = s.active(map, now_ms).into_iter().find(on_map) {
                return EventState::Live { left_ms: e.end_ms - now_ms };
            }
            s.upcoming(map, now_ms)
                .into_iter()
                .find(on_map)
                .map_or(EventState::Unknown, |e| EventState::Upcoming { in_ms: e.start_ms - now_ms })
        });
        out.push(EventLine {
            name,
            display: events::cn_display_name(name).unwrap_or(name).to_string(),
            kinds: lines,
            live,
            scheduled,
        });
    }
    out
}

/// 为一帧构建出的选择器：它在哪里、显示什么、每一项对应哪个种类。
pub struct KindList {
    pub rect: Rect,
    pub scene: Scene,
    items: Vec<(Rect, KindListHit)>,
}

impl KindList {
    /// 以目标输出像素给出的某个点下方的控件。
    pub fn hit(&self, x: i32, y: i32) -> Option<KindListHit> {
        self.items
            .iter()
            .find(|(r, _)| r.contains_point(x as f64, y as f64))
            .map(|(_, hit)| *hit)
    }

    /// 某个种类的项的中心，单位为目标输出的像素。
    pub fn centre(&self, id: u16) -> Option<(i32, i32)> {
        self.centre_of(KindListHit::Kind(id))
    }

    fn centre_of(&self, hit: KindListHit) -> Option<(i32, i32)> {
        self.items
            .iter()
            .find(|(_, k)| *k == hit)
            .map(|(r, _)| ((r.x0 + r.x1) / 2, (r.y0 + r.y1) / 2))
    }

    /// 每个种类项及其中心：数量即该类别下的种类数。
    pub fn controls(&self) -> Vec<(u16, (i32, i32))> {
        self.items
            .iter()
            .filter_map(|(r, hit)| match hit {
                KindListHit::Kind(id) => Some((*id, ((r.x0 + r.x1) / 2, (r.y0 + r.y1) / 2))),
                _ => None,
            })
            .collect()
    }

    /// 每个控件——各行种类以及两个整类别按钮——及其中心。
    pub fn actions(&self) -> Vec<(KindListHit, (i32, i32))> {
        self.items
            .iter()
            .map(|(r, hit)| (*hit, ((r.x0 + r.x1) / 2, (r.y0 + r.y1) / 2)))
            .collect()
    }
}

/// 选择器的几何尺寸，单位为参考像素。
///
/// 宽度按「两列里最长的一项不被截断」取：种类名最长约 77，事件标签最长约 208（实测六张图
/// 两个楼层，最长的是太空港地表的容器「仅暴露的奇袭者箱 20、仅发射塔上的战利品 2」），加上
/// 开关标记、图标、间距与计数，列宽要 308，两列加留白约 632。窄于此标签会带省略号，而被
/// 截掉的事件名会误导人，所以取够宽。
pub const KIND_LIST_W: f32 = 640.0;
const KIND_LIST_ROW: f32 = 18.0;
const KIND_LIST_PAD: f32 = 8.0;
const KIND_LIST_TITLE: f32 = 18.0;
const KIND_LIST_COLS: usize = 2;
const KIND_LIST_TEXT: f32 = 11.0;
/// 每一项的固定部分，单位为参考像素：开关标记的宽度、图标的直径与它前后的间距、
/// 计数最多占的宽度，以及项内的左右留白。
const KIND_LIST_MARK: f32 = 12.0;
const KIND_LIST_ICON: f32 = 12.0;
const KIND_LIST_GAP: f32 = 4.0;
const KIND_LIST_COUNT: f32 = 34.0;
const KIND_LIST_INSET: f32 = 2.0;
/// 事件标签为名称留出的宽度，单位为参考像素：名称不占满整项，事件标签才有地方写。
/// 最长的种类名（「“伐木者”残骸」）约 67 个参考像素，剩下的都给事件标签。
const KIND_LIST_EVENT: f32 = 110.0;
/// 事件一览：每行的高度、标题行的高度，单位为参考像素。
const KIND_LIST_EVENT_ROW: f32 = 16.0;
const KIND_LIST_EVENT_HEAD: f32 = 18.0;
/// 事件一览的行距留白，单位为参考像素。
const KIND_LIST_EVENT_GAP: f32 = 4.0;
/// 计数文字与事件标签的字号，以及关着的种类图标的不透明度。
const KIND_LIST_COUNT_TEXT: f32 = 10.0;
const KIND_LIST_EVENT_TEXT: f32 = 10.0;
const KIND_LIST_OFF_ALPHA: f32 = 0.40;
/// 全选 / 全不选：标题行里的整类别按钮，单位为参考像素。
const KIND_LIST_BTN_TEXT: f32 = 10.0;
const KIND_LIST_BTN_PAD: f32 = 5.0;
const KIND_LIST_BTN_H: f32 = 13.0;
const KIND_LIST_BTN_GAP: f32 = 4.0;

/// `category` 下的种类，按种类表顺序。
fn category_kinds(kinds: &KindTable, category: Category) -> Vec<(u16, &Kind)> {
    (0..kinds.len())
        .filter_map(|i| {
            let id = u16::try_from(i).ok()?;
            let k = kinds.get(id)?;
            (k.category == category.key()).then_some((id, k))
        })
        .collect()
}

/// 事件一览占的高度，单位为参考像素：标题行、每个事件一行，外加上下留白。
fn event_list_height(lines: usize) -> f32 {
    if lines == 0 {
        0.0
    } else {
        KIND_LIST_EVENT_GAP + KIND_LIST_EVENT_HEAD + lines as f32 * KIND_LIST_EVENT_ROW + KIND_LIST_EVENT_GAP
    }
}

/// 选择器的矩形：位于工具栏下方，高度按其行数而定；展开「事件」类别时再加事件一览
/// （`event_lines` 行）。
fn kind_list_rect(lay: &Layout, rows: usize, event_lines: usize) -> Rect {
    let s = lay.scale as f32;
    let bar = toolbar_rect(lay);
    let h = (2.0 * KIND_LIST_PAD + KIND_LIST_TITLE + rows as f32 * KIND_LIST_ROW + event_list_height(event_lines)) * s;
    let w = KIND_LIST_W * s;
    let x0 = ((lay.width as f32 - w) / 2.0).round() as i32;
    let y0 = bar.y1 + (2.0 * s).round() as i32;
    Rect::new(x0, y0, (x0 as f32 + w).round() as i32, (y0 as f32 + h).round() as i32)
}

/// 为一帧构建选择器。相同输入总是得到相同的选择器。
pub fn kind_list(input: &KindListInput<'_>) -> KindList {
    let s = input.lay.scale as f32;
    let kinds = category_kinds(input.kinds, input.category);
    let cols = KIND_LIST_COLS.min(kinds.len().max(1));
    let rows = kinds.len().div_ceil(cols);
    // 「事件」类别展开时，在种类列表下面给一份本图事件一览：每个事件一行，写明它带来哪些
    // 种类、各多少点、现在是什么状态。用户要的是「哪个东西归哪个事件」，不是从 23 个种类里猜。
    let events = match (input.category, input.events) {
        (Category::Events, Some(own)) => event_lines(input.map, input.kinds, own, input.active_bits, input.schedule, input.now_ms),
        _ => Vec::new(),
    };
    let rect = kind_list_rect(input.lay, rows, events.len());
    let (x0, y0, x1, y1) = (rect.x0 as f32, rect.y0 as f32, rect.x1 as f32, rect.y1 as f32);
    let hair = s.max(1.0);
    let radius = 4.5 * s;
    let mut scene = Scene {
        panels: vec![Panel {
            x0,
            y0,
            x1,
            y1,
            radius,
            color: PANEL_BG,
            alpha: 0.96,
        }],
        strokes: vec![Stroke {
            x0: x0 + hair / 2.0,
            y0: y0 + hair / 2.0,
            x1: x1 - hair / 2.0,
            y1: y1 - hair / 2.0,
            radius: (radius - hair / 2.0).max(0.0),
            color: WHITE,
            alpha: 0.16,
            width: hair,
        }],
        ..Scene::default()
    };
    let pad = KIND_LIST_PAD * s;
    let mut items: Vec<(Rect, KindListHit)> = Vec::with_capacity(kinds.len() + 2);
    // 标题行里的 全选 / 全不选，右对齐。工具栏的类别胶囊打开的就是这个选择器，所以整类别开关
    // 没有别处可放（用户反馈，2026-12-16：默认打开的类别在菜单里根本关不掉）。
    let btn_size = KIND_LIST_BTN_TEXT * s;
    let btn_h = KIND_LIST_BTN_H * s;
    let btn_y0 = y0 + pad + (KIND_LIST_TITLE * s - btn_h) / 2.0;
    let btn_y1 = btn_y0 + btn_h;
    let btn_w = |label: &str| text_width(label, btn_size) + 2.0 * KIND_LIST_BTN_PAD * s;
    let off_w = btn_w("全不选");
    let on_w = btn_w("全选");
    let off_x0 = x1 - pad - off_w;
    let on_x0 = off_x0 - KIND_LIST_BTN_GAP * s - on_w;
    for (label, hit, bx0) in [("全选", KindListHit::AllOn, on_x0), ("全不选", KindListHit::AllOff, off_x0)] {
        let bw = btn_w(label);
        scene.strokes.push(Stroke {
            x0: bx0 + hair / 2.0,
            y0: btn_y0 + hair / 2.0,
            x1: bx0 + bw - hair / 2.0,
            y1: btn_y1 - hair / 2.0,
            radius: (btn_h / 2.0 - hair / 2.0).max(0.0),
            color: WHITE,
            alpha: 0.30,
            width: hair,
        });
        scene.texts.push(Text {
            x: bx0 + KIND_LIST_BTN_PAD * s,
            y: btn_y0 + (btn_h - btn_size) / 2.0,
            size: btn_size,
            color: WHITE,
            bold: false,
            text: label.to_string(),
        });
        items.push((Rect::new(bx0 as i32, btn_y0 as i32, (bx0 + bw) as i32, btn_y1 as i32), hit));
    }
    let title = fit(
        &format!("{} · 点选开关（{} 种）", input.category.zh(), kinds.len()),
        KIND_LIST_TITLE * 0.72 * s,
        on_x0 - KIND_LIST_BTN_GAP * s - (x0 + pad),
    );
    scene.texts.push(Text {
        x: x0 + pad,
        y: y0 + pad,
        size: KIND_LIST_TITLE * 0.72 * s,
        color: WHITE,
        bold: true,
        text: title,
    });
    let col_w = (x1 - x0 - 2.0 * pad) / cols as f32;
    let top = y0 + pad + KIND_LIST_TITLE * s;
    // 一项里固定占掉的部分：标记、图标及其间距、事件标签、计数。名称拿剩下的宽度。
    let fixed = 2.0 * KIND_LIST_INSET
        + KIND_LIST_MARK
        + KIND_LIST_GAP
        + KIND_LIST_ICON
        + KIND_LIST_GAP
        + KIND_LIST_GAP
        + KIND_LIST_EVENT
        + KIND_LIST_GAP
        + KIND_LIST_COUNT;
    let count_size = KIND_LIST_COUNT_TEXT * s;
    let event_size = KIND_LIST_EVENT_TEXT * s;
    for (i, (id, kind)) in kinds.iter().enumerate() {
        let col = i / rows.max(1);
        let row = i % rows.max(1);
        let cx = x0 + pad + col as f32 * col_w;
        let ry = top + row as f32 * KIND_LIST_ROW * s;
        let mid = ry + KIND_LIST_ROW * s / 2.0;
        let on = input.enabled.get(*id as usize).copied().unwrap_or(false);
        // 开关标记。
        scene.texts.push(Text {
            x: cx + KIND_LIST_INSET * s,
            y: mid - 0.65 * KIND_LIST_TEXT * s,
            size: KIND_LIST_TEXT * s,
            color: if on { WHITE } else { MUTED },
            bold: on,
            text: if on { "●" } else { "○" }.to_string(),
        });
        // 图标：就是它在地图上的样子 —— 种类自己的字形、徽标的颜色，出口仍是白色方块。
        let icon_x = cx + (KIND_LIST_INSET + KIND_LIST_MARK + KIND_LIST_GAP + KIND_LIST_ICON / 2.0) * s;
        scene.sprites.push(Sprite {
            x: icon_x,
            y: mid,
            size: KIND_LIST_ICON * s,
            icon: icons::for_kind(&kind.category, &kind.subcategory),
            shape: if is_exit(kind) { Shape::Tile } else { Shape::Disc },
            color: kind.color,
            ring: if is_exit(kind) { Some(kind.color) } else { None },
            alpha: if on { 1.0 } else { KIND_LIST_OFF_ALPHA },
        });
        // 中文名。
        let name_x = cx + (KIND_LIST_INSET + KIND_LIST_MARK + KIND_LIST_GAP + KIND_LIST_ICON + KIND_LIST_GAP) * s;
        let name_w = (col_w - fixed) * s;
        let name = fit(&kind.zh, KIND_LIST_TEXT * s, name_w);
        scene.texts.push(Text {
            x: name_x,
            y: mid - 0.65 * KIND_LIST_TEXT * s,
            size: KIND_LIST_TEXT * s,
            color: if on { WHITE } else { MUTED },
            bold: on,
            text: name.clone(),
        });
        // 这个种类的事件点位是哪些事件带来的、各多少点：紧跟名称写明。
        //
        // - 事件专属的种类（本图层上没有任何常驻点位）写「仅<事件名> N」；
        // - 有常驻点位、事件期间又多出点位的种类写「+<事件名> N」——不用「仅」，否则玩家
        //   会以为这个种类平时没有。
        //
        // N 是本图层上该种类**只在**该事件期间存在的点数（区域按区域计）：事件没进行时这
        // 些点不在地图上。琥珀色与地图上事件自带点位的环是同一个颜色、同一个含义。
        if let Some(own) = input.events.map(|e| &e[usize::from(*id)]).filter(|own| !own.events().is_empty()) {
            let text = own
                .events()
                .iter()
                .map(|e| {
                    let display = events::cn_display_name(e.event).unwrap_or(e.event);
                    if own.exclusive() { format!("仅{display} {}", e.points) } else { format!("+{display} {}", e.points) }
                })
                .collect::<Vec<_>>()
                .join("、");
            let event_x = name_x + text_width(&name, KIND_LIST_TEXT * s) + KIND_LIST_GAP * s;
            let room = cx + col_w - (KIND_LIST_INSET + KIND_LIST_COUNT + KIND_LIST_GAP) * s - event_x;
            scene.texts.push(Text {
                x: event_x,
                y: mid - 0.65 * event_size,
                size: event_size,
                color: AMBER,
                bold: false,
                text: fit(&text, event_size, room),
            });
        }
        // 这个图层上有多少属于该种类：右对齐在项的右边缘。
        if let Some(count) = input.counts.and_then(|c| c.get(*id as usize)) {
            let text = count.to_string();
            let w = text_width(&text, count_size);
            scene.texts.push(Text {
                x: cx + col_w - KIND_LIST_INSET * s - w,
                y: mid - 0.65 * count_size,
                size: count_size,
                color: if on && *count > 0 { WHITE } else { MUTED },
                bold: false,
                text,
            });
        }
        items.push((
            Rect::new(cx as i32, ry as i32, (cx + col_w) as i32, (ry + KIND_LIST_ROW * s) as i32),
            KindListHit::Kind(*id),
        ));
    }
    // 事件一览：种类列表下面，每个事件一行。点一行 = 只打开该事件带来的那些种类。
    if !events.is_empty() {
        let head_y = top + rows as f32 * KIND_LIST_ROW * s + KIND_LIST_EVENT_GAP * s;
        let row_h = KIND_LIST_EVENT_ROW * s;
        let head_size = KIND_LIST_EVENT_HEAD * 0.72 * s;
        scene.texts.push(Text {
            x: x0 + pad,
            y: head_y,
            size: head_size,
            color: WHITE,
            bold: true,
            text: format!("本图事件一览（{} 个事件带来点位）", events.len()),
        });
        // 标题行右侧的说明：与 全选 / 全不选 同一套小字。整行都能点，不只是事件名。
        let hint = "点一行：只开它带来的种类";
        let hint_w = text_width(hint, event_size);
        scene.texts.push(Text {
            x: x1 - pad - hint_w,
            y: head_y + (head_size - event_size) / 2.0,
            size: event_size,
            color: MUTED,
            bold: false,
            text: hint.to_string(),
        });
        for (i, line) in events.iter().enumerate() {
            let ry = head_y + KIND_LIST_EVENT_HEAD * s + i as f32 * row_h;
            let mid = ry + row_h / 2.0;
            let state = match (line.live, line.scheduled) {
                (true, EventState::Live { left_ms }) => format!("进行中 · 剩 {}", hms(left_ms)),
                (true, _) => "进行中".to_string(),
                // 排期说它在进行、但这一局没有抽到它（图例读到的才是这一局实际有的事件）：
                // 点位不画，也不能说它「排期中」。
                (false, EventState::Live { .. }) => "排期进行中，本局没有".to_string(),
                (false, EventState::Upcoming { in_ms }) => format!("排期中 · {} 后开始", hms(in_ms)),
                (false, EventState::Unknown) => match input.schedule.map(|s| s.state()) {
                    Some(Source::Unavailable) => "排期不可用".to_string(),
                    Some(Source::Voting) => "排期投票中".to_string(),
                    _ => "未排期".to_string(),
                },
            };
            let state_w = text_width(&state, event_size);
            let state_x = x1 - pad - state_w;
            // 事件名：进行中的用琥珀色（与地图上事件自带点位的环同一个含义），其余用白色。
            scene.texts.push(Text {
                x: x0 + pad,
                y: mid - 0.65 * event_size,
                size: event_size,
                color: if line.live { AMBER } else { WHITE },
                bold: true,
                text: line.display.clone(),
            });
            // 它带来的种类与点数：事件专属的种类写「仅种类 N」，其余写「+种类 N」。
            let kinds_text = line
                .kinds
                .iter()
                .map(|(id, zh, points)| {
                    let exclusive_kind = input.events.is_some_and(|e| e[usize::from(*id)].exclusive());
                    if exclusive_kind { format!("仅{zh} {points}") } else { format!("+{zh} {points}") }
                })
                .collect::<Vec<_>>()
                .join("、");
            let kinds_x = x0 + pad + text_width(&line.display, event_size) + 2.0 * KIND_LIST_GAP * s;
            let room = state_x - KIND_LIST_GAP * s - kinds_x;
            scene.texts.push(Text {
                x: kinds_x,
                y: mid - 0.65 * event_size,
                size: event_size,
                color: MUTED,
                bold: false,
                text: fit(&kinds_text, event_size, room),
            });
            scene.texts.push(Text {
                x: state_x,
                y: mid - 0.65 * event_size,
                size: event_size,
                color: if line.live { AMBER } else { MUTED },
                bold: false,
                text: state,
            });
            items.push((
                Rect::new(x0 as i32, ry as i32, x1 as i32, (ry + row_h) as i32),
                KindListHit::Event(line.name),
            ));
        }
    }
    KindList { rect, scene, items }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use arcradar_core::geo::MapRect;
    use arcradar_core::layout::Mode;
    use arcradar_core::panels::Legend;

    /// 投票期间的排期应答：没有任何已排期事件。
    const VOTING_BODY: &str = r#"{"code":0,"data":{"serverTime":1000,"voteCounting":true,"ongoing":[],"upcoming":[]}}"#;

    /// 一个世界单位等于一个参考像素，一个参考像素等于一个显示器像素。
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
        Similarity {
            scale: 1.0,
            tx: 0.0,
            ty: 0.0,
        }
    }

    /// 21:9 对局内几何：地图窗口、图例、没有任务面板。
    fn panels() -> Panels {
        Panels {
            legend: Some(Legend {
                top: 297,
                bottom: 770,
                pitch: 21.5,
                rows: 11,
                left: 2448,
            }),
            task: None,
            window: Rect::new(504, 149, 2948, 1292),
        }
    }

    const ROWS: &str = r#"{"map":"dam","fetched":1796928904.0,"pack_version":1,"rows":[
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
        }
    }

    impl Fixture {
        fn input(&self) -> SceneInput<'_> {
            SceneInput {
                lay: &self.lay,
                panels: &self.panels,
                transform: &self.transform,
                geo: &self.geo,
                map: "dam",
                layer: 0,
                set: Some(&self.set),
                kinds: &self.kinds,
                enabled: &self.enabled,
                explicit: &self.explicit,
                active_bits: &[],
                config: &self.config,
                schedule: None,
                now_ms: 0,
                show_markers: true,
                show_panel: false,
                mouse: None,
            }
        }
    }

    /// `build` 对 `input` 返回的场景里的各行文字，以自有字符串返回：面板的、数量数字的、
    /// 提示框的，有哪些算哪些。
    fn lines_of(input: &SceneInput<'_>) -> Vec<String> {
        let scene = build(input).scene;
        scene
            .texts
            .into_iter()
            .chain(scene.over_texts)
            .map(|t| t.text)
            .collect()
    }

    fn has(lines: &[String], want: &str) -> bool {
        lines.iter().any(|l| l == want)
    }

    #[test]
    fn a_marker_lands_on_its_screen_pixel_with_its_kinds_icon() {
        let f = fixture();
        let out = build(&f.input());
        // 行 g：世界坐标 (900, 900) 的苔藓 → 屏幕 (900, 900)；自然物种类默认关闭。
        assert!(!out.scene.sprites.iter().any(|s| (s.x - 900.0).abs() < 0.01 && (s.y - 900.0).abs() < 0.01));
        // 行 a：(1000, 500) 的保险柜画在它自己的像素上。
        let s = out
            .scene
            .sprites
            .iter()
            .find(|s| (s.x - 1000.0).abs() < 0.01 && (s.y - 500.0).abs() < 0.01)
            .expect("the safe is drawn");
        assert_eq!(s.icon, icons::for_kind("containers", "security_breach"));
        assert_eq!(s.shape, Shape::Disc);
        assert!((s.size - 32.0).abs() < 0.01, "16 reference pixels at scale 2");
        assert_eq!(s.color, [255, 122, 217]);
        assert_eq!(s.ring, None);
        assert_eq!(s.alpha, BADGE_ALPHA);
        // 行 c：(1000, 400) 的出口是白色方块，比圆片大。
        let exit = out
            .scene
            .sprites
            .iter()
            .find(|s| (s.x - 1000.0).abs() < 0.01 && (s.y - 400.0).abs() < 0.01)
            .expect("the exit is drawn");
        assert_eq!(exit.shape, Shape::Tile);
        assert_eq!(exit.icon, icons::for_kind("locations", "extraction"));
        assert_eq!(exit.ring, Some([53, 224, 106]), "an exit wears its own green ring");
        assert!((exit.size - 28.0).abs() < 0.01, "14 reference pixels at scale 2");
    }

    #[test]
    fn two_markers_in_one_cell_are_one_badge() {
        let f = fixture();
        let out = build(&f.input());
        // 行 a（保险柜，优先级 2）与行 b（武器箱，3）共用一个 52 px 的格子；由优先级较低的
        // 那个代表它。种类不同，所以不戴数量圆点 —— 数字只数与代表行同一种东西的行。
        let in_cell: Vec<&Sprite> = out
            .scene
            .sprites
            .iter()
            .filter(|s| (s.x - 1000.0).abs() <= 16.0 && (s.y - 500.0).abs() <= 16.0)
            .collect();
        assert_eq!(in_cell.len(), 1, "{:?}", out.scene.sprites);
        assert_eq!(in_cell.iter().filter(|s| s.shape == Shape::Disc).count(), 1);
        assert_eq!(in_cell.iter().filter(|s| s.shape == Shape::Dot).count(), 0, "种类不同不戴数量");
        // 只装一个点位的格子没有圆点也没有数量。
        let alone: Vec<&Sprite> = out
            .scene
            .sprites
            .iter()
            .filter(|s| (s.x - 1100.0).abs() <= 16.0 && (s.y - 500.0).abs() <= 16.0)
            .collect();
        assert_eq!(alone.len(), 1);
    }

    /// 同种类的两行落在同一个单元里时戴数量圆点。
    ///
    /// 共享夹具里没有这样一对（行 i 被图例标题挡住、j 独占一格、m 与 n 落进不同的格子），
    /// 所以这里自建一个集合：两行保险柜相距 5 px，在 52 px 的格子里。
    #[test]
    fn two_rows_of_one_kind_in_a_cell_wear_a_count() {
        let f = fixture();
        let text = r#"{"map":"dam","fetched":1796928904.0,"pack_version":1,"rows":[
          {"id":"a","lat":500.0,"lng":1000.0,"category":"containers","subcategory":"security_breach"},
          {"id":"b","lat":500.0,"lng":1005.0,"category":"containers","subcategory":"security_breach"}]}"#;
        let set = MarkerSet::from_json(text, &f.kinds).expect("rows parse");
        let mut input = f.input();
        input.set = Some(&set);
        let out = build(&input);
        let in_cell: Vec<&Sprite> = out
            .scene
            .sprites
            .iter()
            .filter(|s| (s.x - 1000.0).abs() <= 26.0 && (s.y - 500.0).abs() <= 26.0)
            .collect();
        assert_eq!(in_cell.iter().filter(|s| s.shape == Shape::Disc).count(), 1, "{:?}", out.scene.sprites);
        assert_eq!(in_cell.iter().filter(|s| s.shape == Shape::Dot).count(), 1, "同种类的两行戴数量");
        assert!(has(&lines_of(&input), "2"), "{:?}", lines_of(&input));
    }

    #[test]
    fn a_marker_that_would_touch_the_legend_title_is_not_drawn() {
        let f = fixture();
        let out = build(&f.input());
        // 行 i 投影到 (2420, 200)：在图例面板左侧，但它的精灵会伸进判定器测量的标题带
        // （屏幕 x 2456..2800，y 168..232）。
        assert!(!out.scene.sprites.iter().any(|s| (s.x - 2420.0).abs() < 0.01 && (s.y - 200.0).abs() < 0.01));
        // 再往左 30 px 的行 j 会被绘制。
        assert!(out.scene.sprites.iter().any(|s| (s.x - 2390.0).abs() < 0.01 && (s.y - 200.0).abs() < 0.01));
    }

    #[test]
    fn markers_under_the_legend_or_outside_the_map_are_not_drawn() {
        let f = fixture();
        let out = build(&f.input());
        // 行 e 投影到 (2600, 400)：在图例掩膜内。
        assert!(!out.scene.sprites.iter().any(|s| (s.x - 2600.0).abs() < 0.01));
        // 行 f 投影到 (50, 50)：在地图窗口外。
        assert!(!out.scene.sprites.iter().any(|s| (s.x - 50.0).abs() < 0.01));
    }

    #[test]
    fn the_event_panel_shows_the_state_or_the_events() {
        let f = fixture();
        let mut input = f.input();
        input.show_panel = true;
        let unavailable = Schedule::unavailable(0.0);
        input.schedule = Some(&unavailable);
        let lines = lines_of(&input);
        assert!(has(&lines, "事件（按排期）"));
        assert!(has(&lines, "事件排期不可用，暂只显示常驻点位"));

        let body = r#"{"code":0,"data":{"serverTime":1000,"voteCounting":false,
            "ongoing":[{"mapId":"TheDam","eventName":"夜间奇袭","eventNameEn":"Night Raid","startTime":900,"endTime":2000}],
            "upcoming":[{"mapId":"TheDam","eventName":"寒潮","eventNameEn":"Cold Snap","startTime":5000,"endTime":9000}]}}"#;
        let schedule = Schedule::parse(body, 0.0).expect("schedule parses");
        input.schedule = Some(&schedule);
        input.now_ms = 1000;
        let lines = lines_of(&input);
        assert!(has(&lines, "夜间奇袭 · 进行中 · 剩 0:00:01"));
        assert!(has(&lines, "寒潮 · 0:00:04 后开始"));

        let manual = schedule.clone().with_manual(&["Night Raid".to_string()]);
        input.schedule = Some(&manual);
        let lines = lines_of(&input);
        assert!(has(&lines, "Night Raid · 手动"));

        // 排期有应答但这张地图上什么都没列出：没有可说的，不给面板。
        let other_map = r#"{"code":0,"data":{"serverTime":1000,"voteCounting":false,
            "ongoing":[{"mapId":"TheBlueGate","eventName":"夜间奇袭","eventNameEn":"Night Raid","startTime":900,"endTime":2000}],
            "upcoming":[]}}"#;
        let other = Schedule::parse(other_map, 0.0).expect("schedule parses");
        input.schedule = Some(&other);
        let out = build(&input);
        assert!(out.scene.panels.is_empty(), "{:?}", out.scene.panels);
        assert!(!has(&lines_of(&input), "事件（按排期）"));

        // 投票期是一份没有事件的排期：面板会说明为什么没有事件。
        let voting = r#"{"code":0,"data":{"serverTime":1000,"voteCounting":true,"ongoing":[],"upcoming":[]}}"#;
        let voting = Schedule::parse(voting, 0.0).expect("schedule parses");
        input.schedule = Some(&voting);
        assert!(has(&lines_of(&input), "排期投票中，暂只显示常驻点位"));
    }

    #[test]
    fn the_tooltip_stays_inside_the_map_window() {
        let f = fixture();
        let mut input = f.input();
        input.show_panel = false;
        let window = f.panels.window;
        // 行 l 在 (1100, 180)：刚好在地图上边缘下方，提示框会从上边缘外开始；行 n 在
        // (1240, 200)，对应从判定器裁剪区边缘开始的提示框；以及 (1000, 400) 的出口，提示框
        // 落在它的另一侧。
        for mouse in [(1100.0, 180.0), (1240.0, 200.0), (1000.0, 400.0)] {
            input.mouse = Some(mouse);
            let out = build(&input);
            let tip = out.scene.over_panels.last().expect("the tooltip");
            assert!(lines_of(&input).iter().any(|l| l == "保险柜" || l == "撤离点"), "no tooltip at {mouse:?}");
            let r = Rect::new(tip.x0 as i32, tip.y0 as i32, tip.x1 as i32, tip.y1 as i32);
            assert!(r.x0 >= window.x0 && r.y0 >= window.y0 && r.x1 <= window.x1 && r.y1 <= window.y1, "{r:?} leaves {window:?} at {mouse:?}");
        }
    }

    #[test]
    fn no_panel_covers_what_the_gate_and_the_legend_read() {
        let f = fixture();
        let mut input = f.input();
        input.show_panel = true;
        let unavailable = Schedule::unavailable(0.0);
        input.schedule = Some(&unavailable);
        input.mouse = Some((1500.0, 900.0));
        let out = build(&input);
        assert_eq!(out.scene.panels.len(), 1);
        // 标题带与图标列。
        let read = [
            f.lay.rect(gate::TITLE_RECT),
            f.lay.rect([gate::ICON_X0, gate::ICON_Y0, gate::ICON_X1, gate::ICON_Y1]),
        ];
        for p in &out.scene.panels {
            let r = Rect::new(p.x0 as i32, p.y0 as i32, p.x1 as i32, p.y1 as i32);
            for w in &read {
                assert!(r.intersect(w).is_empty(), "{r:?} overlaps {w:?}");
            }
        }
    }

    #[test]
    fn the_tooltip_names_the_kind_and_shows_loot_only_when_there_is_some() {
        let f = fixture();
        let mut input = f.input();
        // 行 a：带名称和战利品区域的保险柜，位于 (1000, 500)。
        input.mouse = Some((1004.0, 498.0));
        let lines = lines_of(&input);
        assert!(has(&lines, "保险柜"));
        assert!(has(&lines, "金库"));
        assert!(has(&lines, "战利品：Vault"));
        // 同一格里的行 b 是武器箱（另一种类），不计入这个保险柜的数字。
        assert!(!lines.iter().any(|l| l.starts_with("共 ")), "{lines:?}");
        // 行 c：出口有名称但没有战利品区域。
        input.mouse = Some((1000.0, 400.0));
        let lines = lines_of(&input);
        assert!(has(&lines, "撤离点"));
        assert!(!lines.iter().any(|l| l.starts_with("战利品")), "{lines:?}");
        // 行 d：第二个没有名称的保险柜。
        input.mouse = Some((1100.0, 500.0));
        let lines = lines_of(&input);
        assert!(has(&lines, "保险柜"));
        assert!(!lines.iter().any(|l| l.starts_with("战利品")), "{lines:?}");
    }

    #[test]
    fn the_tooltip_names_the_event_condition_of_a_row() {
        let f = fixture();
        let mut input = f.input();
        // 行 h：掩膜 512 = 第 9 位 = dam 上的寒潮的掩体。该种类默认关闭，而且只有事件正在进行时
        // 这一行才会被绘制。
        let all = vec![true; f.kinds.len()];
        let cold_snap = [9u8];
        input.enabled = &all;
        input.active_bits = &cold_snap;
        input.mouse = Some((1000.0, 1200.0));
        let lines = lines_of(&input);
        // 这一行没有常驻位，所以写「仅事件」，名字是事件显示名。
        assert!(has(&lines, "仅事件：寒潮"), "{lines:?}");
    }

    #[test]
    fn a_mouse_far_from_every_marker_has_no_tooltip() {
        let f = fixture();
        let mut input = f.input();
        input.mouse = Some((1500.0, 900.0));
        let out = build(&input);
        assert!(out.scene.panels.is_empty());
        assert!(out.scene.over_panels.is_empty());
        assert!(!out.scene.texts.iter().any(|t| t.text.starts_with("共 ")));
    }

    #[test]
    fn the_tooltip_is_drawn_over_the_markers_it_lands_on() {
        // (1000, 500) 的保险柜：它的提示框在光标旁边打开，鼠标放在它的左上方，让提示框落在徽标
        // 上。提示框进入叠加层在精灵之后绘制的那一层，所以徽标盖不住它。
        //
        // 鼠标要够近才悬停得到（徽标半径 16/2 + 4 = 12 个参考像素，scale 2 下是 24 px），而提示框
        // 从光标右下方 14/18 个参考像素处打开，所以 y 要略小于 482 —— 否则提示框的上边缘正好落在
        // 徽标判定框的下边缘上，交集为空。
        let f = fixture();
        let mut input = f.input();
        input.mouse = Some((988.0, 480.0));
        let out = build(&input);
        let tip = out.scene.over_panels.last().expect("the tooltip");
        let tip_rect = Rect::new(tip.x0 as i32, tip.y0 as i32, tip.x1 as i32, tip.y1 as i32);
        let covered = out
            .scene
            .sprites
            .iter()
            .any(|s| !tip_rect.intersect(&Rect::new((s.x - 18.0) as i32, (s.y - 18.0) as i32, (s.x + 18.0) as i32, (s.y + 18.0) as i32)).is_empty());
        assert!(covered, "the fixture must have a marker under the tooltip: {tip_rect:?}");
        assert!(out.scene.panels.is_empty(), "the tooltip is not an ordinary panel");
        assert!(out.scene.over_texts.iter().any(|t| t.text == "保险柜"), "its text goes with it");
        // 点位之上没有画别的东西。
        input.mouse = None;
        let out = build(&input);
        assert!(out.scene.over_panels.is_empty() && out.scene.over_texts.is_empty());
    }

    #[test]
    fn the_same_input_gives_the_same_scene() {
        let f = fixture();
        let mut input = f.input();
        input.show_panel = true;
        let unavailable = Schedule::unavailable(0.0);
        input.schedule = Some(&unavailable);
        input.mouse = Some((1004.0, 498.0));
        assert_eq!(build(&input).scene, build(&input).scene);
    }

    #[test]
    fn hidden_markers_or_panels_leave_only_what_was_asked_for() {
        let f = fixture();
        let mut input = f.input();
        input.show_markers = false;
        let out = build(&input);
        assert!(out.scene.sprites.is_empty());
        assert_eq!(out.selected, 0);
        input.show_markers = true;
        input.set = None;
        assert!(build(&input).scene.sprites.is_empty());
    }

    #[test]
    fn a_bunker_without_its_event_is_not_drawn() {
        let f = fixture();
        let mut input = f.input();
        let all = vec![true; f.kinds.len()];
        input.enabled = &all;
        // 第 9 位是 dam 上的寒潮；没有事件在进行，所以掩体被隐藏。
        let hidden = build(&input);
        assert!(!hidden.scene.sprites.iter().any(|s| (s.y - 1200.0).abs() < 0.01));
        // 寒潮进行中时它会被绘制。
        let bits = [9u8];
        input.active_bits = &bits;
        let shown = build(&input);
        assert!(shown.scene.sprites.iter().any(|s| (s.y - 1200.0).abs() < 0.01));
    }

    #[test]
    fn the_marker_under_the_mouse_fades_and_is_the_one_the_tooltip_names() {
        let f = fixture();
        let mut input = f.input();
        // 保险柜徽标在缩放 2 下横向 16 个参考像素（32 px），再加 HOVER_PAD：光标离中心 22 px
        // 算落在它上面，离 26 px 则不算。
        input.mouse = Some((1022.0, 500.0));
        assert!(has(&lines_of(&input), "保险柜"));
        let out = build(&input);
        let on = |x: f32| out.scene.sprites.iter().find(|s| (s.x - x).abs() < 0.01 && (s.y - 500.0).abs() < 0.01).expect("a safe");
        assert_eq!(on(1000.0).alpha, BADGE_HOVER_ALPHA, "the badge under the mouse fades");
        assert_eq!(on(1100.0).alpha, BADGE_ALPHA, "the others do not");
        input.mouse = Some((1026.0, 500.0));
        assert!(!has(&lines_of(&input), "保险柜"));
    }

    fn bar_input<'a>(lay: &'a Layout, kinds: &'a KindTable, enabled: &'a [bool], mode: &'a str, status: &'a str, preset: &'a str) -> ToolbarInput<'a> {
        ToolbarInput {
            lay,
            mode,
            status,
            own: false,
            categories: category_counts(kinds, enabled),
            preset,
            icon_scale: 1.0,
            badge_alpha: 1.0,
            recognition: None,
        }
    }

    #[test]
    fn the_event_panel_sits_at_the_legend_s_foot_and_nothing_is_drawn_onto_it() {
        let f = fixture();
        let mut input = f.input();
        let unavailable = Schedule::unavailable(0.0);
        input.schedule = Some(&unavailable);
        input.show_panel = true;
        // 图例那一列底部的两行，位于地图窗口内：不在地图视图上，不在图例自己的行上，并且在
        // 测量图例的那条带子右侧。
        let (b, _) = event_panel(&input).expect("the event panel");
        assert_eq!(b.rect(), Rect::new(2500, 1200, 2940, 1280));
        let legend = f.panels.legend.expect("the fixture has a legend");
        assert!(b.y0 >= legend.bottom as f32 && b.x0 > f.lay.x(panels::ICON_X1) as f32, "{:?} vs legend {legend:?}", b.rect());
        let reach = ref_px(REACH, f.lay.scale) as f32;

        // 绘制出来的东西都没有伸到面板上。
        let drawn = |i: &SceneInput<'_>| -> Vec<(f32, f32)> { build(i).scene.sprites.iter().map(|s| (s.x, s.y)).collect() };
        for (x, y) in &drawn(&input) {
            let r = Rect::new((x - reach) as i32, (y - reach) as i32, (x + reach) as i32, (y + reach) as i32);
            assert!(r.intersect(&b.rect()).is_empty(), "badge at ({x}, {y}) reaches onto {:?}", b.rect());
        }

        // 图例的行够到面板位置时，面板保持在这些行的下方；连标题加一行都放不下时不给面板。
        // 两个独立的夹具：`input` 持有它所读取的那一个的引用。
        let mut tall = f.panels;
        tall.legend.as_mut().expect("legend").bottom = 1150;
        let mut taller = f.panels;
        taller.legend.as_mut().expect("legend").bottom = 1180;
        input.panels = &tall;
        let (kept, _) = event_panel(&input).expect("the event panel below the legend's last row");
        assert!(kept.y0 >= 1150.0, "{:?}", kept.rect());
        input.panels = &taller;
        assert!(event_panel(&input).is_none(), "no room for the title and one line");
    }

    #[test]
    fn a_badge_that_would_reach_under_the_toolbar_is_not_drawn() {
        let f = fixture();
        let bar = toolbar_rect(&f.lay);
        let out = build(&f.input());
        // 行 k 在 (1000, 160)：它的徽标会伸到工具栏下边缘（y 140）之上。
        assert!(bar.y1 < 160 && 160 - ref_px(REACH, f.lay.scale) < bar.y1);
        assert!(!out.scene.sprites.iter().any(|s| (s.x - 1000.0).abs() < 0.01 && (s.y - 160.0).abs() < 0.01));
        // 行 l 在 (1100, 180)，不碰工具栏。
        assert!(out.scene.sprites.iter().any(|s| (s.x - 1100.0).abs() < 0.01 && (s.y - 180.0).abs() < 0.01));
        // 没有精灵伸进工具栏。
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
                // 参考坐标 y 40..70，HUD（y 0..35）与地图（上边缘 74.5）之间的空隙。
                assert_eq!((r.y0, r.y1), (lay.y(40.0).round() as i32, lay.y(70.0).round() as i32), "{w}x{h}");
                assert!(r.y0 >= lay.y(35.0).round() as i32 && r.y1 <= lay.y(74.5).round() as i32, "{w}x{h}");
                assert!(((r.x0 + r.x1) as f64 / 2.0 - w as f64 / 2.0).abs() <= 1.0, "{w}x{h}: not centred");
                assert!(r.x0 >= 0 && r.x1 <= w, "{w}x{h}: {r:?}");
            }
        }
        // 实测的对局内地图窗口从工具栏下方开始。
        let f = fixture();
        let r = toolbar_rect(&f.lay);
        assert_eq!(r, Rect::new(780, 80, 2660, 140));
        assert!(r.y1 <= f.panels.window.y0, "{r:?} overlaps the map {:?}", f.panels.window);
    }

    #[test]
    fn every_control_answers_where_it_is_drawn_and_the_bar_itself_does_not() {
        let f = fixture();
        let t = toolbar(&bar_input(&f.lay, &f.kinds, &f.enabled, "安保协议", "专属点位 50 个", "默认"));
        let mut actions = vec![
            ToolbarAction::All,
            ToolbarAction::Default,
            ToolbarAction::IconScale,
            ToolbarAction::BadgeAlpha,
        ];
        actions.extend(Category::ALL.iter().map(|c| ToolbarAction::Category(*c)));
        assert_eq!(t.items.len(), actions.len());
        for a in actions {
            let (x, y) = t.centre(a).expect("control");
            assert_eq!(t.hit(x, y), Some(a));
            assert!(t.rect.contains_point(x as f64, y as f64), "{a:?} is outside the bar");
        }
        // 工具栏自己的留白被吞掉，不触发任何动作。
        assert_eq!(t.hit(t.rect.x0 + 2, t.rect.y0 + 2), None);
        assert_eq!(t.hit(t.rect.x1 - 2, t.rect.y1 - 2), None);
        // 工具栏之外没有任何响应。
        assert_eq!(t.hit(t.rect.x1 + 10, (t.rect.y0 + t.rect.y1) / 2), None);
        assert_eq!(t.hit(t.rect.x0 - 10, (t.rect.y0 + t.rect.y1) / 2), None);
    }

    #[test]
    fn the_mode_the_pills_and_the_preset_never_overlap() {
        let f = fixture();
        let all = vec![true; f.kinds.len()];
        for enabled in [&f.enabled, &all] {
            for (mode, status, preset) in [
                ("常驻", "无专属点位", "默认"),
                ("安保协议", "专属点位 50 个", "全部"),
                ("一个非常非常长的活动名字", "专属点位 1234 个", "一个很长的预设名字"),
            ] {
                let t = toolbar(&bar_input(&f.lay, &f.kinds, enabled, mode, status, preset));
                let right = |text: &Text| text.x + text_width(&text.text, text.size);
                // 先是模式，再是标签，然后是胶囊，最后是右侧的预设区块。
                let (m, tag) = (&t.scene.texts[0], &t.scene.texts[1]);
                assert!(right(m) <= tag.x, "{m:?} runs into {tag:?}");
                assert!(right(tag) <= t.items[0].rect.x0 as f32, "{tag:?} runs into the first pill");
                let last = &t.items[t.items.len() - 1].rect;
                let preset_label = t.scene.texts.last().expect("preset label");
                assert!(last.x1 as f32 <= preset_label.x, "the last pill runs into {preset_label:?}");
                for text in &t.scene.texts {
                    assert!(
                        text.x >= t.rect.x0 as f32 && right(text) <= t.rect.x1 as f32,
                        "{text:?} leaves the bar {:?}",
                        t.rect
                    );
                }
                // 超出自己空间的名称会被截断，固定文案的标签从不截断。
                assert_eq!(tag.text, status);
                if text_width(mode, m.size) > m.x + 0.0 && mode.chars().count() > 8 {
                    assert!(m.text.ends_with('…'), "{m:?}");
                }
            }
        }
    }

    #[test]
    fn the_bar_shows_the_mode_the_counts_and_the_preset() {
        let f = fixture();
        let t = toolbar(&bar_input(&f.lay, &f.kinds, &f.enabled, "安保协议", "专属点位 50 个", "默认"));
        let texts: Vec<&str> = t.scene.texts.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(texts[0], "安保协议");
        assert_eq!(texts[1], "专属点位 50 个");
        for want in [
            "容器", "8/30", "地点", "7/19", "自然物", "0/11", "事件", "0/23", "全部", "默认", "预设",
            // 两个显示设置控件带着它们当前的值。
            "大小", "1×", "不透明", "100%",
        ] {
            assert!(texts.contains(&want), "{want} missing from {texts:?}");
        }
        // 工具栏一个描边，每个有种类打开的类别一个，每个按钮一个（全部、默认、大小、不透明）。
        assert_eq!(t.scene.strokes.len(), 1 + 2 + 4);
        assert_eq!(t.scene.panels.len(), 1);
        // 什么都没打开的类别没有描边，文字为灰色。第一个描边是工具栏自己的边框。
        let nature = t.centre(ToolbarAction::Category(Category::Nature)).expect("nature");
        let outlined = t.scene.strokes[1..]
            .iter()
            .any(|s| s.x0 <= nature.0 as f32 && s.x1 >= nature.0 as f32 && s.y0 <= nature.1 as f32 && s.y1 >= nature.1 as f32);
        assert!(!outlined, "an empty category is not outlined");
        // 每个类别胶囊都带自己的图标。
        assert_eq!(t.scene.sprites.len(), 4);
        assert_eq!(t.scene, toolbar(&bar_input(&f.lay, &f.kinds, &f.enabled, "安保协议", "专属点位 50 个", "默认")).scene);
    }

    #[test]
    fn the_lift_is_not_drawn_like_an_exit_tile() {
        let kinds = KindTable::builtin();
        let kind = |sub: &str| kinds.get(kinds.id_of("locations", sub).expect("kind")).expect("kind");
        let extraction = kind("extraction");
        let hatch = kind("hatch");
        let lift = kind("mast_lift");
        assert!(is_exit(extraction));
        assert!(is_exit(hatch));
        assert!(!is_exit(lift), "the lift must not get the exit tile");
        assert_ne!(lift.color, extraction.color, "the lift has a colour of its own");
        assert!(size_for(lift) > size_for(extraction), "the disc is larger than the exit tile");
    }

    #[test]
    fn the_category_picker_lists_its_kinds_and_each_item_is_one_switch() {
        let kinds = KindTable::builtin();
        let lay = Layout::new(Mode::Center, 3440, 1440);
        let enabled = kinds.defaults();
        let list = kind_list(&KindListInput {
            lay: &lay,
            category: Category::Locations,
            kinds: &kinds,
            enabled: &enabled,
            counts: None,
            events: None,
            map: "dam",
            active_bits: &[],
            schedule: None,
            now_ms: 0,
        });
        // 该类别下的每个种类，按表顺序，没有别的。
        let want: Vec<u16> = (0..kinds.len() as u16)
            .filter(|id| kinds.get(*id).is_some_and(|k| k.category == "locations"))
            .collect();
        assert_eq!(list.controls().iter().map(|(id, _)| *id).collect::<Vec<_>>(), want);
        // 在工具栏下方、输出之内，且不压在工具栏上。
        assert!(list.rect.y0 > toolbar_rect(&lay).y1, "the picker overlaps the bar");
        assert!(list.rect.x0 >= 0 && list.rect.x1 <= lay.width as i32);
        assert!(list.rect.y1 <= lay.height as i32, "the picker leaves the output: {:?}", list.rect);
        // 每个中心命中它自己的种类；留白处不命中任何东西。
        for (id, (x, y)) in list.controls() {
            assert_eq!(list.hit(x, y), Some(KindListHit::Kind(id)));
        }
        assert_eq!(list.hit(list.rect.x0 + 2, list.rect.y0 + 2), None);
        // 名称就是种类的名称，并标出开或关。
        let texts: Vec<&str> = list.scene.texts.iter().map(|t| t.text.as_str()).collect();
        assert!(texts.iter().any(|s| s.contains("能量电池")), "{texts:?}");
        assert!(texts.iter().any(|s| s.contains("●")), "an enabled kind is marked on");
        assert!(texts.iter().any(|s| s.contains("○")), "a disabled kind is marked off");
        // 全选 / 全不选：标题行里的两个整类别开关，各有自己的命中区。
        assert!(texts.contains(&"全选"), "{texts:?}");
        assert!(texts.contains(&"全不选"), "{texts:?}");
        let actions = list.actions();
        assert_eq!(actions.iter().filter(|(h, _)| matches!(h, KindListHit::Kind(_))).count(), want.len());
        for hit in [KindListHit::AllOn, KindListHit::AllOff] {
            let (_, (x, y)) = actions.iter().find(|(h, _)| *h == hit).unwrap_or_else(|| panic!("{hit:?}"));
            assert_eq!(list.hit(*x, *y), Some(hit));
        }
        // 两个按钮都不会落到某个种类上，也不会超出选择器。
        for (hit, (x, y)) in actions.iter().filter(|(h, _)| !matches!(h, KindListHit::Kind(_))) {
            assert!(list.rect.x0 <= *x && *x < list.rect.x1);
            assert!(list.hit(*x, *y) == Some(*hit), "a button centre must hit the button, not a kind");
        }
    }

    #[test]
    fn the_counts_are_the_kinds_of_each_category_that_are_on() {
        let kinds = KindTable::builtin();
        assert_eq!(category_counts(&kinds, &kinds.defaults()), [(8, 30), (7, 19), (0, 11), (0, 23)]);
        assert_eq!(category_counts(&kinds, &vec![true; kinds.len()]), [(30, 30), (19, 19), (11, 11), (23, 23)]);
        // 83 个种类分在四个类别里；范围外的种类不属于任何类别。
        let total: usize = category_counts(&kinds, &kinds.defaults()).iter().map(|(_, n)| n).sum();
        assert_eq!(total, kinds.len());
    }

    #[test]
    fn the_mode_tag_names_the_live_event_and_what_it_has_of_its_own() {
        let body = r#"{"code":0,"data":{"serverTime":1000,"voteCounting":false,
            "ongoing":[{"mapId":"TheDam","eventName":"夜间奇袭","eventNameEn":"Night Raid","startTime":900,"endTime":2000}],
            "upcoming":[]}}"#;
        let live = Schedule::parse(body, 0.0).expect("schedule parses");
        assert_eq!(mode_tag("dam", Some(&live), 1000, 50), ("夜间奇袭".to_string(), "专属点位 50 个".to_string(), true));
        // 正在进行、但没有对应点位的事件。
        assert_eq!(mode_tag("dam", Some(&live), 1000, 0), ("夜间奇袭".to_string(), "无专属点位".to_string(), false));
        // 另一张地图：那里没有正在进行的事件，而且该事件已经结束。
        assert_eq!(mode_tag("blue-gate", Some(&live), 1000, 0), ("常驻".to_string(), "无专属点位".to_string(), false));
        assert_eq!(mode_tag("dam", Some(&live), 3000, 0).0, "常驻");
        // 排期不可达：如实说明，不论是否配置了事件。
        let down = Schedule::unavailable(0.0);
        assert_eq!(mode_tag("dam", Some(&down), 1000, 0), ("常驻".to_string(), "排期不可用".to_string(), false));
        assert_eq!(mode_tag("dam", None, 1000, 0), ("常驻".to_string(), "排期不可用".to_string(), false));
        assert_eq!(
            mode_tag("dam", Some(&down.clone().with_manual(&["Night Raid".to_string()])), 1000, 3),
            ("Night Raid".to_string(), "排期不可用".to_string(), false)
        );
        // 投票期是一份没有事件的排期，不是失败。
        let voting = r#"{"code":0,"data":{"serverTime":1000,"voteCounting":true,"ongoing":[],"upcoming":[]}}"#;
        let voting = Schedule::parse(voting, 0.0).expect("schedule parses");
        assert_eq!(mode_tag("dam", Some(&voting), 1000, 0), ("常驻".to_string(), "无专属点位".to_string(), false));
    }

    #[test]
    fn a_name_read_off_the_legend_wins_over_the_schedule() {
        let body = r#"{"code":0,"data":{"serverTime":1000,"voteCounting":false,
            "ongoing":[{"mapId":"TheDam","eventName":"夜间奇袭","eventNameEn":"Night Raid","startTime":900,"endTime":2000}],
            "upcoming":[]}}"#;
        let live = Schedule::parse(body, 0.0).expect("schedule parses");
        // 图例显示 收获季节，排期显示 夜间奇袭：以画面为准。
        assert_eq!(
            mode_tag_named(Some("收获季节"), "dam", Some(&live), 1000, 0),
            ("收获季节".to_string(), "无专属点位".to_string(), false)
        );
        assert_eq!(
            mode_tag_named(Some("收获季节"), "dam", Some(&live), 1000, 12),
            ("收获季节".to_string(), "专属点位 12 个".to_string(), true)
        );
        // 有了从画面读到的名称，排期状态不再决定标签。
        let down = Schedule::unavailable(0.0);
        assert_eq!(
            mode_tag_named(Some("收获季节"), "dam", Some(&down), 1000, 0),
            ("收获季节".to_string(), "无专属点位".to_string(), false)
        );
        // 没读到名称：排期照旧行事。
        assert_eq!(mode_tag_named(None, "dam", Some(&live), 1000, 0).0, "夜间奇袭");
    }

    /// 与这两个键出现之前逐位相同的默认场景：读默认配置（两个键都缺）画出来的每一帧，
    /// 与把「内置尺寸、内置不透明度」写死的那一份输入画出来的完全相等。
    #[test]
    fn the_default_display_settings_draw_exactly_the_built_in_badges() {
        let f = fixture();
        // 缺这两个键的配置读出来就是内置值。
        let missing: Config = serde_json::from_str("{}").expect("an empty config parses");
        assert_eq!((missing.icon_scale, missing.badge_alpha), (1.0, 1.0));
        assert_eq!((f.config.icon_scale, f.config.badge_alpha), (1.0, 1.0));
        // 写死的那一份：1.0 与 1.0 就是「不缩放、不改不透明度」。
        let hard = Config { icon_scale: 1.0, badge_alpha: 1.0, ..f.config.clone() };
        for mouse in [None, Some((1004.0, 498.0))] {
            let mut input = f.input();
            input.mouse = mouse;
            let out = build(&input);
            let mut fixed = input;
            fixed.config = &hard;
            assert_eq!(out.scene, build(&fixed).scene, "mouse {mouse:?}");
            assert_eq!(out.selected, build(&fixed).selected);
            assert_eq!(out.drawn, build(&fixed).drawn);
        }
        let mut input = f.input();
        let out = build(&input);
        let safe = out.scene.sprites.iter().find(|s| (s.x - 1000.0).abs() < 0.01 && (s.y - 500.0).abs() < 0.01).expect("a safe");
        assert_eq!(safe.size, 32.0, "16 reference pixels at scale 2, unscaled");
        assert_eq!(safe.alpha, 1.0);
        let exit = out.scene.sprites.iter().find(|s| (s.x - 1000.0).abs() < 0.01 && (s.y - 400.0).abs() < 0.01).expect("an exit");
        assert_eq!(exit.size, 28.0);
        // 伸展距离与抽稀网格在默认倍数下就是原来的常量。
        assert_eq!(reach_for(1.0), REACH);
        assert_eq!(ref_px(reach_for(1.0), f.lay.scale), ref_px(REACH, f.lay.scale));
        assert_eq!(f.config.cell * 1.0 * f.lay.scale, f.config.cell * f.lay.scale);
        // 悬停仍然让路。
        input.mouse = Some((1004.0, 498.0));
        let hovered = build(&input);
        let safe = hovered.scene.sprites.iter().find(|s| (s.x - 1000.0).abs() < 0.01 && (s.y - 500.0).abs() < 0.01).expect("a safe");
        assert_eq!(safe.alpha, BADGE_HOVER_ALPHA);
    }

    /// 图标大小改变徽标、数量圆点、悬停命中半径与抽稀网格；不透明度改变徽标的不透明度。
    #[test]
    fn the_display_settings_scale_the_badges_their_counts_and_their_reach() {
        let mut f = fixture();
        f.config.icon_scale = 2.0;
        f.config.badge_alpha = 0.4;
        let mut input = f.input();
        let out = build(&input);
        let safe = out.scene.sprites.iter().find(|s| (s.x - 1000.0).abs() < 0.01 && (s.y - 500.0).abs() < 0.01).expect("a safe");
        assert_eq!(safe.size, 64.0, "twice the diameter");
        assert_eq!(safe.alpha, 0.4);
        assert_eq!(reach_for(2.0), 30.0, "the reach doubles with the badge");
        // 悬停命中半径跟着徽标走：徽标半径 32 px 再加 4 个参考像素（×2）是 40 px，
        // 光标离中心 38 px 算落在它上面，44 px 则不算。
        input.mouse = Some((1038.0, 500.0));
        assert!(has(&lines_of(&input), "保险柜"));
        input.mouse = Some((1044.0, 500.0));
        assert!(!has(&lines_of(&input), "保险柜"));
        // 悬停的那个仍然让路：取两者中更淡的那个。
        input.mouse = Some((1004.0, 498.0));
        let out = build(&input);
        let safe = out.scene.sprites.iter().find(|s| (s.x - 1000.0).abs() < 0.01 && (s.y - 500.0).abs() < 0.01).expect("a safe");
        assert_eq!(safe.alpha, BADGE_HOVER_ALPHA.min(0.4));
    }

    /// 放大后数量圆点与它的数字跟着徽标走。
    #[test]
    fn a_count_dot_scales_with_its_badge() {
        let f = fixture();
        let text = r#"{"map":"dam","fetched":1796928904.0,"pack_version":1,"rows":[
          {"id":"a","lat":500.0,"lng":1000.0,"category":"containers","subcategory":"security_breach"},
          {"id":"b","lat":500.0,"lng":1005.0,"category":"containers","subcategory":"security_breach"}]}"#;
        let set = MarkerSet::from_json(text, &f.kinds).expect("rows parse");
        for (scale, size, text_size) in [(1.0, 32.0f32, 15.0f32), (2.0, 64.0, 30.0)] {
            let mut config = Config::default();
            config.icon_scale = scale;
            let mut input = f.input();
            input.set = Some(&set);
            input.config = &config;
            let out = build(&input);
            let dot = out.scene.sprites.iter().find(|s| s.shape == Shape::Dot).expect("a count dot");
            assert_eq!(out.scene.sprites.iter().filter(|s| s.shape == Shape::Disc).map(|s| s.size).next(), Some(size));
            // 圆点贴在徽标右下角：按徽标尺寸的比例处。
            let disc = out.scene.sprites.iter().find(|s| s.shape == Shape::Disc).expect("a disc");
            assert!((dot.x - (disc.x + COUNT_AT * size)).abs() < 0.01 && (dot.y - (disc.y + COUNT_AT * size)).abs() < 0.01);
            let count = out.scene.texts.iter().find(|t| t.text == "2").expect("the count");
            assert!((count.size - text_size).abs() < 0.01, "{} vs {text_size}", count.size);
        }
    }

    /// 选择器里的每一项带着种类自己的图标与颜色，以及这个图层上它的点数。
    #[test]
    fn the_picker_draws_each_kind_with_its_own_icon_colour_and_count() {
        let f = fixture();
        let kinds = &f.kinds;
        let counts = kind_row_counts(&f.set, kinds, 0, &[]);
        let list = kind_list(&KindListInput {
            lay: &f.lay,
            category: Category::Containers,
            kinds,
            enabled: &f.enabled,
            counts: Some(&counts),
            events: None,
            map: "dam",
            active_bits: &[],
            schedule: None,
            now_ms: 0,
        });
        // 每个种类一项图标，图标就是它在地图上的样子。
        let want: Vec<u16> = (0..kinds.len() as u16)
            .filter(|id| kinds.get(*id).is_some_and(|k| k.category == "containers"))
            .collect();
        let icons: Vec<u16> = list.scene.sprites.iter().map(|s| s.icon).collect();
        for id in &want {
            let kind = kinds.get(*id).expect("kind");
            assert!(icons.contains(&icons::for_kind(&kind.category, &kind.subcategory)), "{} has no icon", kind.subcategory);
        }
        assert_eq!(list.scene.sprites.len(), want.len());
        let safe = kinds.id_of("containers", "security_breach").expect("safe");
        let sprite = list.scene.sprites.iter().find(|s| s.icon == icons::for_kind("containers", "security_breach")).expect("the safe");
        assert_eq!(sprite.color, [255, 122, 217], "the badge's own colour");
        assert_eq!(sprite.shape, Shape::Disc);
        assert_eq!(sprite.alpha, 1.0, "a kind that is on is drawn in full");
        // 中文名还在。
        let texts: Vec<&str> = list.scene.texts.iter().map(|t| t.text.as_str()).collect();
        assert!(texts.contains(&"保险柜"), "{texts:?}");
        // 点数：夹具里 8 行保险柜（图例挡掉的也算，它们确实在数据里）。
        assert_eq!(counts[usize::from(safe)], 8);
        assert!(texts.iter().any(|t| *t == "8"), "{texts:?}");
        // 没有点数时不显示数字。
        let bare = kind_list(&KindListInput { counts: None, ..KindListInput {
            lay: &f.lay,
            category: Category::Containers,
            kinds,
            enabled: &f.enabled,
            counts: None,
            events: None,
            map: "dam",
            active_bits: &[],
            schedule: None,
            now_ms: 0,
        } });
        assert!(!bare.scene.texts.iter().any(|t| t.text == "8"));
    }

    /// 选择器在每个种类后面写明它涉及的事件与点数，两种文案：
    /// 事件专属的种类写「仅<事件名> N」，有常驻点位的种类写「+<事件名> N」。
    /// 不论种类在哪个类别 —— 事件带来的点位大量落在「事件」类别之外。
    #[test]
    fn the_picker_names_the_events_a_kind_is_involved_in() {
        let f = fixture();
        let kinds = &f.kinds;
        // 大坝：第 9 位是寒潮。
        let text = r#"{"map":"dam","rows":[
          {"lat":0.0,"lng":0.0,"category":"events","subcategory":"bunker","eventConditionMask":512},
          {"lat":10.0,"lng":0.0,"category":"events","subcategory":"bunker","eventConditionMask":512},
          {"lat":20.0,"lng":0.0,"category":"containers","subcategory":"base_container","eventConditionMask":512},
          {"lat":30.0,"lng":0.0,"category":"nature","subcategory":"moss","eventConditionMask":1},
          {"lat":40.0,"lng":0.0,"category":"nature","subcategory":"moss","eventConditionMask":512},
          {"lat":50.0,"lng":0.0,"category":"nature","subcategory":"moss","eventConditionMask":640}]}"#;
        let set = MarkerSet::from_json(text, kinds).expect("rows parse");
        let own = markers::kind_events(&set, kinds, 0);

        // 「事件」类别：地堡只有事件行 → 「仅寒潮 2」。
        let events_list = kind_list(&KindListInput {
            lay: &f.lay,
            category: Category::Events,
            kinds,
            enabled: &f.enabled,
            counts: None,
            events: Some(&own),
            map: "dam",
            active_bits: &[],
            schedule: None,
            now_ms: 0,
        });
        let tags: Vec<&Text> = events_list.scene.texts.iter().filter(|t| t.color == AMBER).collect();
        assert_eq!(tags.len(), 1, "{:?}", events_list.scene.texts);
        assert_eq!(tags[0].text, "仅寒潮 2");
        // 标签跟在名称后面，比名称小一号，落在同一行里。
        let name = events_list.scene.texts.iter().find(|t| t.text == "地堡").expect("the bunker's name");
        assert!(tags[0].x >= name.x + text_width(&name.text, name.size), "{name:?} vs {:?}", tags[0]);
        assert!(tags[0].size < name.size && (tags[0].y - name.y).abs() < name.size, "{name:?} vs {:?}", tags[0]);

        // 「容器」类别：容器这一行只在寒潮期间 → 同样是「仅寒潮 1」。事件带来的点位不在
        // 「事件」类别里时也要标出来。
        let containers = kind_list(&KindListInput {
            lay: &f.lay,
            category: Category::Containers,
            kinds,
            enabled: &f.enabled,
            counts: None,
            events: Some(&own),
            map: "dam",
            active_bits: &[],
            schedule: None,
            now_ms: 0,
        });
        assert!(containers.scene.texts.iter().any(|t| t.text == "仅寒潮 1"), "{:?}", containers.scene.texts);

        // 「自然物」类别：苔藓有一行常驻 → 写「+」，不写「仅」；它涉及两个事件（640 的那一行
        // 在夜间奇袭与寒潮期间都出现），两个都写。
        let nature = kind_list(&KindListInput {
            lay: &f.lay,
            category: Category::Nature,
            kinds,
            enabled: &f.enabled,
            counts: None,
            events: Some(&own),
            map: "dam",
            active_bits: &[],
            schedule: None,
            now_ms: 0,
        });
        assert!(nature.scene.texts.iter().any(|t| t.text == "+夜间奇袭 1、+寒潮 2"), "{:?}", nature.scene.texts);

        // 没有归属数据的种类不写标签。
        let bare = kind_list(&KindListInput { events: None, ..KindListInput {
            lay: &f.lay,
            category: Category::Events,
            kinds,
            enabled: &f.enabled,
            counts: None,
            events: Some(&own),
            map: "dam",
            active_bits: &[],
            schedule: None,
            now_ms: 0,
        } });
        assert!(!bare.scene.texts.iter().any(|t| t.color == AMBER));
    }

    /// 展开「事件」类别时，种类列表下面给出本图事件一览：每个带来点位的事件一行，
    /// 写明它带来哪些种类、各多少点、现在是什么状态；每一行都能点。
    #[test]
    fn the_events_category_also_lists_every_event_that_brings_points() {
        let f = fixture();
        let kinds = &f.kinds;
        let text = r#"{"map":"dam","rows":[
          {"lat":0.0,"lng":0.0,"category":"events","subcategory":"bunker","eventConditionMask":512},
          {"lat":10.0,"lng":0.0,"category":"containers","subcategory":"base_container","eventConditionMask":512},
          {"lat":20.0,"lng":0.0,"category":"containers","subcategory":"base_container","eventConditionMask":128},
          {"lat":30.0,"lng":0.0,"category":"nature","subcategory":"moss","eventConditionMask":1},
          {"lat":40.0,"lng":0.0,"category":"nature","subcategory":"moss","eventConditionMask":640}]}"#;
        let set = MarkerSet::from_json(text, kinds).expect("rows parse");
        let own = markers::kind_events(&set, kinds, 0);

        // 没有排期：只说进行中 / 未排期。
        let lines = event_lines("dam", kinds, &own, &[9], None, 0);
        assert_eq!(lines.len(), 2, "只有寒潮与夜间奇袭带来点位");
        assert_eq!(lines[0].name, "Night Raid", "按事件位表的顺序；没有点位的事件不列");
        let night = lines.iter().find(|l| l.name == "Night Raid").expect("夜间奇袭");
        assert_eq!(night.display, "夜间奇袭", "事件显示名");
        assert_eq!(night.kinds, [(u16::from(kinds.id_of("containers", "base_container").unwrap()), "容器".to_string(), 1),
            (u16::from(kinds.id_of("nature", "moss").unwrap()), "苔藓".to_string(), 1)]);
        assert!(!night.live && night.scheduled == EventState::Unknown);
        let cold = lines.iter().find(|l| l.name == "Cold Snap").expect("寒潮");
        assert_eq!(cold.display, "寒潮");
        assert!(cold.live, "第 9 位在进行中");
        // 事件专属的种类（地堡、容器）排在有常驻点位的种类（苔藓）前面；两者之间按种类 id。
        assert_eq!(cold.kinds.len(), 3, "地堡、容器、苔藓");
        let names: Vec<&str> = cold.kinds.iter().map(|(_, zh, _)| zh.as_str()).collect();
        assert_eq!(names, ["容器", "地堡", "苔藓"], "{names:?}");

        // 排期里有它：写明时间。
        let body = r#"{"code":0,"data":{"serverTime":1000,"voteCounting":false,
            "ongoing":[{"mapId":"TheDam","eventName":"夜间奇袭","eventNameEn":"Night Raid","startTime":900,"endTime":2000}],
            "upcoming":[{"mapId":"TheDam","eventName":"寒潮","eventNameEn":"Cold Snap","startTime":5000,"endTime":9000}]}}"#;
        let schedule = Schedule::parse(body, 0.0).expect("schedule parses");
        let timed = event_lines("dam", kinds, &own, &[], Some(&schedule), 1000);
        let night = timed.iter().find(|l| l.name == "Night Raid").expect("夜间奇袭");
        assert_eq!(night.scheduled, EventState::Live { left_ms: 1000 });
        let cold = timed.iter().find(|l| l.name == "Cold Snap").expect("寒潮");
        assert_eq!(cold.scheduled, EventState::Upcoming { in_ms: 4000 }, "5000 ms 开始、现在是 1000 ms：还有 4 秒");

        // 一览画在种类列表下面；每一行都能点，点的是那个事件。
        let list = kind_list(&KindListInput {
            lay: &f.lay,
            category: Category::Events,
            kinds,
            enabled: &f.enabled,
            counts: None,
            events: Some(&own),
            map: "dam",
            active_bits: &[9],
            schedule: None,
            now_ms: 0,
        });
        let texts: Vec<&str> = list.scene.texts.iter().map(|t| t.text.as_str()).collect();
        assert!(texts.contains(&"本图事件一览（2 个事件带来点位）"), "{texts:?}");
        assert!(texts.contains(&"寒潮"), "{texts:?}");
        assert!(texts.contains(&"进行中"), "{texts:?}");
        assert!(texts.contains(&"未排期"), "{texts:?}");
        // 排期说它在进行、但这一局没有抽到它：点位不画，也不能说它「排期中」。
        let misread = kind_list(&KindListInput {
            schedule: Some(&schedule),
            now_ms: 1000,
            active_bits: &[],
            ..KindListInput {
                lay: &f.lay,
                category: Category::Events,
                kinds,
                enabled: &f.enabled,
                counts: None,
                events: Some(&own),
                map: "dam",
                active_bits: &[9],
                schedule: None,
                now_ms: 0,
            }
        });
        let misread_texts: Vec<&str> = misread.scene.texts.iter().map(|t| t.text.as_str()).collect();
        assert!(misread_texts.contains(&"排期进行中，本局没有"), "{misread_texts:?}");
        assert!(misread_texts.contains(&"排期中 · 0:00:04 后开始"), "{misread_texts:?}");
        assert!(!misread_texts.contains(&"未排期"), "{misread_texts:?}");
        // 这一局确实抽到了夜间奇袭（第 7 位）：进行中，并带上排期给的剩余时间。
        let live = kind_list(&KindListInput {
            schedule: Some(&schedule),
            now_ms: 1000,
            active_bits: &[7],
            ..KindListInput {
                lay: &f.lay,
                category: Category::Events,
                kinds,
                enabled: &f.enabled,
                counts: None,
                events: Some(&own),
                map: "dam",
                active_bits: &[],
                schedule: None,
                now_ms: 0,
            }
        });
        let live_texts: Vec<&str> = live.scene.texts.iter().map(|t| t.text.as_str()).collect();
        assert!(live_texts.contains(&"进行中 · 剩 0:00:01"), "{live_texts:?}");
        assert!(!live_texts.contains(&"排期进行中，本局没有"), "{live_texts:?}");
        // 排期不可用与投票中各自说明为什么没有排期。
        for (state, want) in [
            (Schedule::unavailable(0.0), "排期不可用"),
            (Schedule::parse(VOTING_BODY, 0.0).expect("voting"), "排期投票中"),
        ] {
            let down = kind_list(&KindListInput {
                schedule: Some(&state),
                ..KindListInput {
                    lay: &f.lay,
                    category: Category::Events,
                    kinds,
                    enabled: &f.enabled,
                    counts: None,
                    events: Some(&own),
                    map: "dam",
                    active_bits: &[],
                    schedule: None,
                    now_ms: 0,
                }
            });
            let down_texts: Vec<&str> = down.scene.texts.iter().map(|t| t.text.as_str()).collect();
            assert_eq!(down_texts.iter().filter(|t| **t == want).count(), 2, "{down_texts:?}");
            assert!(!down_texts.contains(&"未排期"), "{down_texts:?}");
        }
        // 事件行落在种类行下面，且在选择器之内。
        let head = list.scene.texts.iter().find(|t| t.text.starts_with("本图事件一览")).expect("the heading");
        let last_kind = list.controls().into_iter().map(|(_, (x, y))| y).fold(i32::MIN, i32::max);
        assert!(head.y > last_kind as f32, "{head:?} vs {last_kind}");
        assert!(head.y < list.rect.y1 as f32);
        for name in ["Night Raid", "Cold Snap"] {
            let hit = KindListHit::Event(name);
            let (_, (x, y)) = list.actions().into_iter().find(|(h, _)| *h == hit).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(list.hit(x, y), Some(hit));
            assert!(y > last_kind, "事件行在种类行下面");
        }

        // 别的类别不画事件一览。
        let containers = kind_list(&KindListInput {
            lay: &f.lay,
            category: Category::Containers,
            kinds,
            enabled: &f.enabled,
            counts: None,
            events: Some(&own),
            map: "dam",
            active_bits: &[9],
            schedule: None,
            now_ms: 0,
        });
        assert!(!containers.scene.texts.iter().any(|t| t.text.starts_with("本图事件一览")));
    }

    /// 点数与画在地图上的口径一致：不在这个图层上的、事件没在进行的都不算。
    #[test]
    fn the_counts_follow_the_layer_and_the_live_events() {
        let f = fixture();
        let kinds = &f.kinds;
        let safe = usize::from(kinds.id_of("containers", "security_breach").expect("safe"));
        let bunker = usize::from(kinds.id_of("events", "bunker").expect("bunker"));
        let all = kind_row_counts(&f.set, kinds, 0, &[]);
        assert_eq!(all[safe], 8);
        // 掩体只在寒潮（第 9 位）进行时出现。
        assert_eq!(all[bunker], 0);
        let cold = kind_row_counts(&f.set, kinds, 0, &[9u8]);
        assert_eq!(cold[bunker], 1);
        // 夹具里的行都没有写图层，所以每一层都有它们。
        assert_eq!(kind_row_counts(&f.set, kinds, 1, &[])[safe], 8);
        // 图层：写了 zlayers 的行只出现在指定图层上。
        let layered = r#"{"map":"dam","fetched":1.0,"pack_version":1,"rows":[
          {"id":"a","lat":500.0,"lng":1000.0,"category":"containers","subcategory":"security_breach","zlayers":1}]}"#;
        let layered = MarkerSet::from_json(layered, kinds).expect("rows parse");
        assert_eq!(kind_row_counts(&layered, kinds, 0, &[])[safe], 1);
        assert_eq!(kind_row_counts(&layered, kinds, 1, &[])[safe], 0);
    }

    /// 刷新区域按区域计：一个区域是一个物件，它的候选位置不是几个物件。
    #[test]
    fn an_area_counts_once_however_many_candidate_positions_it_has() {
        let kinds = KindTable::builtin();
        // 蓝门公布的奇袭者箱区域是 24 个：24 团、每团三行，团与团相距一千个单位。
        let mut rows = String::from(r#"{"map":"blue-gate","fetched":1.0,"pack_version":1,"rows":["#);
        for b in 0..24 {
            for i in 0..3 {
                rows.push_str(&format!(
                    r#"{{"lat":{},"lng":{},"category":"containers","subcategory":"raider_cache"}},"#,
                    (i * 10) as f64,
                    (b * 1000 + i * 5) as f64
                ));
            }
        }
        // 飓风物资箱出现在突袭者箱的位置：它落进第一个区域里，是同一个地方的另一个种类。
        rows.push_str(r#"{"lat":5.0,"lng":5.0,"category":"containers","subcategory":"hurricane_cache"},"#);
        // 弹药箱是单个物件。
        rows.push_str(r#"{"lat":900.0,"lng":900.0,"category":"containers","subcategory":"ammo_crate"}"#);
        rows.push_str("]}");
        let set = MarkerSet::from_json(&rows, &kinds).expect("rows parse");
        assert_eq!(set.zones.areas.len(), 24, "the blobs are the areas");
        let counts = kind_row_counts(&set, &kinds, 0, &[]);
        let cache = usize::from(kinds.id_of("containers", "raider_cache").expect("cache"));
        let hurricane = usize::from(kinds.id_of("containers", "hurricane_cache").expect("hurricane cache"));
        let ammo = usize::from(kinds.id_of("containers", "ammo_crate").expect("ammo crate"));
        assert_eq!(counts[cache], 24, "72 candidate positions are 24 objects");
        assert_eq!(counts[hurricane], 1, "the guest kind shares that one area");
        assert_eq!(counts[ammo], 1);
    }

    /// 识别状态：找参考图时显示「正在识别地图…」，扫完一遍或超时后显示失败，不在两者之间来回跳。
    #[test]
    fn the_recognition_state_goes_from_searching_to_failed_and_stays() {
        let f = fixture();
        assert_eq!(recognition(Duration::ZERO, false), Recognition::Searching);
        assert_eq!(recognition(Duration::from_secs(4), false), Recognition::Searching, "a slow but normal lock is not a failure");
        assert_eq!(recognition(RECOGNITION_TIMEOUT, false), Recognition::Failed);
        assert_eq!(recognition(Duration::from_millis(1200), true), Recognition::Failed, "every reference missed");
        assert_eq!(Recognition::Searching.zh(), "正在识别地图…");
        assert_eq!(Recognition::Failed.zh(), "识别失败，可导出诊断");
        // 工具栏显示状态而不是模式：没有模式名，控件照旧在。
        let mut input = bar_input(&f.lay, &f.kinds, &f.enabled, "常驻", "无专属点位", "默认");
        input.recognition = Some(Recognition::Searching);
        let t = toolbar(&input);
        let texts: Vec<&str> = t.scene.texts.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(texts[0], "正在识别地图…");
        assert!(!texts.contains(&"常驻"), "{texts:?}");
        assert_eq!(t.items.len(), 8, "the controls stay where they are");
        for a in [ToolbarAction::All, ToolbarAction::Default, ToolbarAction::IconScale, ToolbarAction::BadgeAlpha] {
            let (x, y) = t.centre(a).expect("control");
            assert_eq!(t.hit(x, y), Some(a));
        }
        // 状态文案是固定的，同一状态两次构建得到同一个工具栏：不会每帧重排。
        assert_eq!(t.scene, toolbar(&input).scene);
        // 失败用琥珀色，与「识别中」的白色区分开。
        input.recognition = Some(Recognition::Failed);
        let failed = toolbar(&input);
        assert_eq!(failed.scene.texts[0].text, "识别失败，可导出诊断");
        assert_eq!(failed.scene.texts[0].color, AMBER);
        // 状态文字不会压到第一个胶囊上。
        let first = failed.items[0].rect;
        let right = failed.scene.texts[0].x + text_width(&failed.scene.texts[0].text, failed.scene.texts[0].size);
        assert!(right <= first.x0 as f32, "{right} runs into {first:?}");
    }

    /// 两个显示设置控件显示当前值，各有各的命中区。
    #[test]
    fn the_bar_shows_the_display_settings_and_each_control_hits_itself() {
        let f = fixture();
        let mut input = bar_input(&f.lay, &f.kinds, &f.enabled, "常驻", "无专属点位", "默认");
        input.icon_scale = 1.25;
        input.badge_alpha = 0.6;
        let t = toolbar(&input);
        let texts: Vec<&str> = t.scene.texts.iter().map(|x| x.text.as_str()).collect();
        assert!(texts.contains(&"1.25×"), "{texts:?}");
        assert!(texts.contains(&"60%"), "{texts:?}");
        for a in [ToolbarAction::IconScale, ToolbarAction::BadgeAlpha] {
            let (x, y) = t.centre(a).expect("control");
            assert_eq!(t.hit(x, y), Some(a));
            assert!(t.rect.contains_point(x as f64, y as f64), "{a:?} is outside the bar");
        }
        assert_eq!(percent(1.0), "100%");
        assert_eq!(percent(0.2), "20%");
        assert_eq!(scale_text(1.0), "1×");
        assert_eq!(scale_text(1.25), "1.25×");
    }
}
