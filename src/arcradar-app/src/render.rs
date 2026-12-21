//! 叠加层场景构建：引擎输出加点位数据 → `Scene`。
//!
//! 纯逻辑：不涉及 Win32、OpenCV 与 I/O。相同输入总是得到相等的场景，这正是画面没有任何变化时
//! 叠加层可以跳过呈现的原因。
//!
//! 点位数据：随数据包分发的国服点位。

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
/// 徽标的不透明度，以及鼠标悬停其上时的不透明度：它会给玩家正指着的目标让路而淡出。
const BADGE_ALPHA: f32 = 1.0;
const BADGE_HOVER_ALPHA: f32 = 0.30;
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
/// 点位在各个方向上超出中心的距离，单位为参考像素：按最大徽标上的数量圆点算
/// （0.40 × 18 + 15.4 / 2 = 14.9），向上取整。
const REACH: f64 = 15.0;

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

/// 徽标直径，单位为参考像素。出口是带环的白色方块，这个尺寸下横向约占 18.7 个参考像素——
/// 仍比圆片的 16 大，又不会遮住周围的地图。2026-12-15 从 18 / 16 缩小：用户要求图标更小，
/// 而在蓝门拥挤的地下地图上徽标会互相重叠。
fn size_for(kind: &Kind) -> f64 {
    if is_exit(kind) { 14.0 } else { 16.0 }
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

/// 用文字描述一行的事件条件：由地图自己的事件位表给各位命名。
fn event_text(mask: u64, map: &str) -> String {
    let names: Vec<&str> = events::event_bits(map)
        .iter()
        .filter(|(_, bit)| *bit < 64 && mask & (1u64 << bit) != 0)
        .map(|(name, _)| *name)
        .collect();
    if names.is_empty() {
        "事件：无".to_string()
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
    if let Some(mask) = row.mask {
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
    // 图例的标题带、图标列和字形条带由判定器和面板检测器从屏幕上读取。徽标会碰到它们的点位
    // 不绘制：否则会改变下一帧判定器读到的内容（参见 `panels::keepout`）。
    let reach = ref_px(REACH, scale);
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
                input.config.show_datamined,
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
                input.config.cell * scale,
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
                let r = ((size_for(kind) / 2.0 + HOVER_PAD) * scale) as f32;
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
        let size = (size_for(kind) * scale) as f32;
        let alpha = if hovered == Some(i) { BADGE_HOVER_ALPHA } else { BADGE_ALPHA };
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
            let ts = (COUNT_TEXT * scale) as f32;
            let tw = text_width(&text, ts);
            let dot = (((tw as f64 / scale) + 2.0 * COUNT_PAD).max(COUNT_DOT) * scale).ceil() as f32;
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
pub const TOOLBAR_Y0: f64 = 40.0;
pub const TOOLBAR_Y1: f64 = 70.0;
pub const TOOLBAR_W: f64 = 760.0;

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

    pub fn zh(self) -> &'static str {
        match self {
            Self::Containers => "容器",
            Self::Locations => "地点",
            Self::Nature => "自然物",
            Self::Events => "活动物件",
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
    // 标签只有三种固定文案，保留完整宽度；会被截断的是可能很长的事件名。
    let status_w = text_width(input.status, status_size).min((free - mode_gap).max(0.0));
    let mode_w = (free - mode_gap - status_w).max(0.0);
    let mode = fit(input.mode, mode_size, mode_w);
    let status = fit(input.status, status_size, status_w);

    let mut x = x0 + BAR_PAD * s;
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

/// 工具栏下方的类别选择器：某个类别下的各个种类，每一项都是本次地图会话的一个开关。
///
/// 光靠工具栏只有四个整类别开关（外加 全部 / 默认）；用户觉得粒度太粗（2026-12-15）：选择器
/// 列出该类别下的单个种类，每点一次切换一个。它在工具栏下方有自己的窗口，所以工具栏的固定
/// 布局保持原样。
pub struct KindListInput<'a> {
    pub lay: &'a Layout,
    pub category: Category,
    pub kinds: &'a KindTable,
    pub enabled: &'a [bool],
}

/// 点击选择器所触发的动作：打开或关闭某一个种类，或打开或关闭整个类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KindListHit {
    Kind(u16),
    AllOn,
    AllOff,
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
pub const KIND_LIST_W: f32 = 540.0;
const KIND_LIST_ROW: f32 = 16.0;
const KIND_LIST_PAD: f32 = 8.0;
const KIND_LIST_TITLE: f32 = 18.0;
const KIND_LIST_COLS: usize = 2;
const KIND_LIST_TEXT: f32 = 11.0;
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

/// 选择器的矩形：位于工具栏下方，高度按其行数而定。
pub fn kind_list_rect(lay: &Layout, rows: usize) -> Rect {
    let s = lay.scale as f32;
    let bar = toolbar_rect(lay);
    let h = (2.0 * KIND_LIST_PAD + KIND_LIST_TITLE + rows as f32 * KIND_LIST_ROW) * s;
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
    let rect = kind_list_rect(input.lay, rows);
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
    for (i, (id, kind)) in kinds.iter().enumerate() {
        let col = i / rows.max(1);
        let row = i % rows.max(1);
        let cx = x0 + pad + col as f32 * col_w;
        let ry = top + row as f32 * KIND_LIST_ROW * s;
        let on = input.enabled.get(*id as usize).copied().unwrap_or(false);
        let text = format!("{} {}", if on { "●" } else { "○" }, kind.zh);
        scene.texts.push(Text {
            x: cx + 2.0 * s,
            y: ry + 1.0 * s,
            size: KIND_LIST_TEXT * s,
            color: if on { WHITE } else { MUTED },
            bold: on,
            text: fit(&text, KIND_LIST_TEXT * s, col_w - 4.0 * s),
        });
        items.push((
            Rect::new(cx as i32, ry as i32, (cx + col_w) as i32, (ry + KIND_LIST_ROW * s) as i32),
            KindListHit::Kind(*id),
        ));
    }
    KindList { rect, scene, items }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcradar_core::geo::MapRect;
    use arcradar_core::layout::Mode;
    use arcradar_core::panels::Legend;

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

    /// 国服 21:9 对局内几何：地图窗口、图例、没有任务面板。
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
        assert!(has(&lines, "事件：Cold Snap"));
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
        assert_eq!(r, Rect::new(960, 80, 2480, 140));
        assert!(r.y1 <= f.panels.window.y0, "{r:?} overlaps the map {:?}", f.panels.window);
    }

    #[test]
    fn every_control_answers_where_it_is_drawn_and_the_bar_itself_does_not() {
        let f = fixture();
        let t = toolbar(&bar_input(&f.lay, &f.kinds, &f.enabled, "安保协议", "专属点位 50 个", "默认"));
        let mut actions = vec![ToolbarAction::All, ToolbarAction::Default];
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
        for want in ["容器", "8/30", "地点", "7/19", "自然物", "0/11", "活动物件", "0/23", "全部", "默认", "预设"] {
            assert!(texts.contains(&want), "{want} missing from {texts:?}");
        }
        // 工具栏一个描边，每个有种类打开的类别一个，每个按钮一个。
        assert_eq!(t.scene.strokes.len(), 1 + 2 + 2);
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

}
