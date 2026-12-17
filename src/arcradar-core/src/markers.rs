//! 一张地图的标记行：加载、筛选、投影与屏幕网格抽稀。
//!
//! 行保持紧凑：种类是种类表的索引，
//! 两个自由文本字段是本集合字符串表的索引。
//! 这里不缓存任何屏幕位置 —— 一行总是按当前锁定的那张参考图的几何来投影。
//!
//! 标记数据 © MetaForge — <https://metaforge.app/arc-raiders>

use std::collections::HashMap;

use serde_json::Value;

use crate::events;
use crate::geo::Geo;
use crate::kinds::{Kind, KindTable};
use crate::lock::Similarity;
use crate::zones::{self, Zones};

/// 没有 `instanceName` / `lootAreas` 的行所用的字符串表索引。
pub const NONE: u32 = u32::MAX;

/// 一个标记。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Row {
    /// 公开数据给出的世界坐标（y 向南，x 向东）。
    pub lat: f64,
    pub lng: f64,
    /// 图层位掩码；行没有给出时为 [`u32::MAX`]（所有图层）。
    pub layers: u32,
    /// 种类表的索引。
    pub kind: u16,
    /// `eventConditionMask`。行没有给出时为 `None`，表示始终存在；`Some(0)` 是一个
    /// 不指向任何事件的真实掩码。
    pub mask: Option<u64>,
    /// 批量（数据挖掘）标记：`added_by == "MetaForge"`。
    pub bulk: bool,
    /// [`MarkerSet::strings`] 中的 `instanceName`，或 [`NONE`]。
    pub name: u32,
    /// [`MarkerSet::strings`] 中的 `lootAreas`，或 [`NONE`]。
    pub loot: u32,
}

/// 一张地图的全部标记。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarkerSet {
    pub map: String,
    /// 取到这些行时的 Unix 秒。
    pub fetched: f64,
    pub pack_version: u32,
    pub rows: Vec<Row>,
    /// 驻留的 `instanceName` / `lootAreas` 值。
    pub strings: Vec<String>,
    /// 本图各区域种类的刷新区域，以及哪些行是哪个区域的候选位置：区域种类的行画在
    /// 其区域中心，一个区域就是一个标记。
    pub zones: Zones,
}

impl MarkerSet {
    /// 解析数据包或缓存文件。只保留有文档的字段；
    /// `(category, subcategory)` 不是范围内种类（`quests`、`arc` 等）的行会被丢弃，
    /// 所以行下标就是 `select` 返回的那些。
    pub fn from_json(text: &str, kinds: &KindTable) -> Result<Self, String> {
        let root: Value = serde_json::from_str(text).map_err(|e| format!("点位文件无法解析: {e}"))?;
        let map = root.get("map").and_then(Value::as_str).ok_or("点位文件缺少 map")?;
        let rows = root.get("rows").and_then(Value::as_array).ok_or("点位文件缺少 rows")?;
        let mut set = Self {
            map: map.to_string(),
            fetched: root.get("fetched").and_then(Value::as_f64).unwrap_or(0.0),
            pack_version: root.get("pack_version").and_then(Value::as_u64).unwrap_or(0) as u32,
            rows: Vec::with_capacity(rows.len()),
            strings: Vec::new(),
            zones: Zones::default(),
        };
        let mut ids: HashMap<&str, u32> = HashMap::new();
        for (i, r) in rows.iter().enumerate() {
            let text = |name: &str| r.get(name).and_then(Value::as_str).unwrap_or_default();
            let (category, subcategory) = (text("category"), text("subcategory"));
            if !KindTable::in_scope(category) {
                continue;
            }
            let Some(kind) = kinds.id_of(category, subcategory) else { continue };
            let coord = |name: &str| {
                r.get(name)
                    .and_then(Value::as_f64)
                    .ok_or_else(|| format!("点位第 {i} 行缺少 {name}"))
            };
            let layers = match r.get("zlayers").and_then(Value::as_i64) {
                Some(n) => n.clamp(0, u32::MAX as i64) as u32,
                None => u32::MAX,
            };
            set.rows.push(Row {
                lat: coord("lat")?,
                lng: coord("lng")?,
                layers,
                kind,
                mask: r.get("eventConditionMask").and_then(Value::as_u64),
                bulk: text("added_by") == "MetaForge",
                name: intern(&mut set.strings, &mut ids, text("instanceName")),
                loot: intern(&mut set.strings, &mut ids, text("lootAreas")),
            });
        }
        let zones = zones::zones(&set, kinds);
        set.zones = zones;
        Ok(set)
    }

    /// 一行的 `instanceName`，没有时为 `""`。
    pub fn name(&self, row: &Row) -> &str {
        self.strings.get(row.name as usize).map_or("", String::as_str)
    }

    /// 一行的 `lootAreas`；约 1.5 % 的行带有该字段。
    pub fn loot(&self, row: &Row) -> Option<&str> {
        self.strings.get(row.loot as usize).map(String::as_str)
    }
}

fn intern<'a>(strings: &mut Vec<String>, ids: &mut HashMap<&'a str, u32>, text: &'a str) -> u32 {
    if text.is_empty() {
        return NONE;
    }
    if let Some(&i) = ids.get(text) {
        return i;
    }
    let i = strings.len() as u32;
    strings.push(text.to_string());
    ids.insert(text, i);
    i
}

/// 一个画出的标记：代表其屏幕网格单元的那一行。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    /// [`MarkerSet::rows`] 的下标（也是 [`decimate`] 的 `screen` 切片的下标）。
    pub row: u32,
    pub x: f32,
    pub y: f32,
    pub kind: u16,
    /// 落入该单元的行数，含代表行。
    pub count: u32,
    /// 该单元是否带有仅因当前地图模式才出现在地图上的行：单元带有模式自带的标记，
    /// 不论它是否由这些行代表。
    ///
    pub mode: bool,
    /// 代表行所属的刷新区域，是 [`MarkerSet::zones`] 的下标：
    /// 区域是一个对象，只画一次，
    /// 它的半径就是要搜索的范围。
    pub zone: Option<u32>,
}

/// [`select`] 留下的内容。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selection {
    /// [`MarkerSet::rows`] 的下标，按行序。
    pub rows: Vec<u32>,
    /// 对 `rows` 中的每一行，它是否仅因进行中的事件才出现在地图上：即当前地图模式
    /// 自带的标记。
    pub own: Vec<bool>,
    /// 其中有多少行仅因进行中的事件才出现在地图上。
    pub mode_specific: usize,
    /// 该图层上有多少行是进行中的事件带来的，不论其种类是否打开：即当前地图模式
    /// 自有的内容。
    pub mode_total: usize,
}

/// 要画出的行的下标：在 `layer` 上、种类已启用、不是批量标记（除非 `show_datamined`），
/// 且在进行中的事件下可见。`unknown` 收集本图事件表没有命名的掩码位，每位只收一次；
/// 这样的位永远不会隐藏任何行。
///
/// 仅因某个进行中的事件才出现在地图上的行 —— 当前地图模式自带的标记 —— 即使其种类
/// 关闭也会画出，只要没有人按名字切换过该种类：`explicit` 保存用户设置过的种类
/// （配置、预设或工具栏），按种类 id。用户按名字关掉的种类保持关闭。
/// `Selection::own` 对每个保留下来的行说明它是否属于这类。
///
/// `Selection::own` 对每个保留下来的行说明它是否属于这类。
#[allow(clippy::too_many_arguments)]
pub fn select(
    set: &MarkerSet,
    kinds: &KindTable,
    layer: u32,
    enabled: &[bool],
    explicit: &[bool],
    active_bits: &[u8],
    show_datamined: bool,
    unknown: &mut Vec<u8>,
) -> Selection {
    let table = events::event_bits(&set.map);
    let known = table_bits(table);
    let mut out = Selection::default();
    for (i, row) in set.rows.iter().enumerate() {
        let Some(kind) = kinds.get(row.kind) else { continue };
        // 超出 32 位掩码的图层下标不属于任何行。
        if layer >= 32 || row.layers & (1 << layer) == 0 {
            continue;
        }
        if row.bulk && !show_datamined {
            continue;
        }
        let mode = mode_specific(row, kind, table, active_bits);
        out.mode_total += mode as usize;
        if !enabled.get(row.kind as usize).copied().unwrap_or(false)
            && (explicit.get(row.kind as usize).copied().unwrap_or(true) || !mode)
        {
            continue;
        }
        if shown(known, table, row, kind, active_bits, unknown) {
            out.rows.push(i as u32);
            out.own.push(mode);
            out.mode_specific += mode as usize;
        }
    }
    out
}

fn table_bits(table: &[(&str, u8)]) -> u64 {
    table.iter().fold(0, |m, (_, b)| m | (1u64 << b))
}

/// 判定一行所用的事件掩码。
///
/// 只在某个事件期间存在的种类，无论自身掩码怎么写，都按该事件的位判定 —— 在事件表
/// 里没有该事件的地图上，则按自身掩码判定。
fn event_mask(row: &Row, kind: &Kind, table: &[(&str, u8)]) -> Option<u64> {
    match events::event_only(&kind.subcategory).and_then(|ev| table.iter().find(|(n, _)| *n == ev)) {
        Some((_, bit)) => Some(1u64 << bit),
        None => row.mask,
    }
}

/// 一行是否仅因某个进行中的事件才出现在地图上：它的事件掩码不含任何常驻位，
/// 且指向一个进行中的事件。
fn mode_specific(row: &Row, kind: &Kind, table: &[(&str, u8)], active_bits: &[u8]) -> bool {
    event_mask(row, kind, table)
        .is_some_and(|m| m & 1 == 0 && active_bits.iter().any(|b| *b < 64 && m & (1 << b) != 0))
}

/// 一行在其所属地图上的事件可见性。
fn shown(
    known: u64,
    table: &[(&str, u8)],
    row: &Row,
    kind: &Kind,
    active_bits: &[u8],
    unknown: &mut Vec<u8>,
) -> bool {
    let mask = event_mask(row, kind, table);
    let Some(mask) = mask else { return true };
    let mut rest = mask & !1;
    while rest != 0 {
        let bit = rest.trailing_zeros() as u8;
        rest &= rest - 1;
        if known & (1 << bit) == 0 && !unknown.contains(&bit) {
            unknown.push(bit);
        }
    }
    // `events::visible` 按所有地图事件表的并集判定某一位；本图没有的位不能隐藏该行，
    // 而完全不指向任何事件的掩码（`Some(0)`）保持隐藏。
    events::visible(Some(mask), active_bits, unknown) || (mask != 0 && mask & known == 0)
}

/// `rows` 的屏幕像素，顺序不变。`rows` 是 [`MarkerSet::rows`] 的下标。
///
/// 是刷新区域候选位置的行投影到该区域中心：游戏会从这些位置里挑一个，所以把位置
/// 本身画出来，
/// 会在只有一个对象的地方画出一团标记。
pub fn project(set: &MarkerSet, geo: &Geo, t: &Similarity, rows: &[u32], out: &mut Vec<(f32, f32)>) {
    out.clear();
    out.reserve(rows.len());
    for &i in rows {
        let row = &set.rows[i as usize];
        let (lat, lng) = set.zones.area(i).map_or((row.lat, row.lng), |zone| zone.centre);
        let (x, y) = geo.world_to_image(lat, lng);
        let (sx, sy) = t.to_screen(x, y);
        out.push((sx as f32, sy as f32));
    }
}

/// 把这些行抽稀成每个 `cell_px` 屏幕单元一个标记。
///
/// `screen` 为 `set` 的每一行各持有一个位置 —— `screen[i]` 就是 `set.rows[i]` 的位置 ——
/// 非有限的位置表示该行未被选中，所以调用方把 [`project`] 的输出散布到一个稠密数组上。
/// 于是 `Cell::row` 是 `set.rows` 里的行下标，
/// `count` 统计该单元内被选中的行数。
///
/// 网格锚定在 `origin`，即已锁定参考图原点的屏幕位置，所以单元随地图一起移动，
/// 拖动地图时标记保持在原来的单元里。固定在屏幕上的网格则会在标记上扫过，
/// 每单元选中的行也随之变化：在用户的大坝截屏上，平移 13 px 就让 171 个画出标记中的
/// 167 个换了位置。
/// 单元在任何缩放下都是屏幕上的 `cell_px`，符合密度规则。
///
/// 每个单元内种类优先级最低者胜出，平局取离单元中心最近的行。代表行不满足 `visible`
/// 的单元被丢弃；其余单元里优先级最低的前 `max` 个存活（平局按位置决定，所以帧与帧
/// 之间存活的是同样的单元）。单元按优先级、再按 y、再按 x 排序，`dropped` 统计上限
/// 裁掉了多少。
///
/// 一个区域无论有多少行落入该单元都只算一次：它的行是同一个对象的备选位置，
/// 而不是多个对象。
///
/// `mode` 与 `screen` 一样，为 `set` 的每一行各持有一个标志：该行是否仅因当前地图
/// 模式才出现在地图上。含有任何这类行的单元就属于该模式。
#[allow(clippy::too_many_arguments)]
pub fn decimate(
    set: &MarkerSet,
    kinds: &KindTable,
    screen: &[(f32, f32)],
    mode: &[bool],
    visible: &dyn Fn(&Cell) -> bool,
    cell_px: f64,
    origin: (f64, f64),
    max: usize,
) -> Decimated {
    struct Best {
        cell: Cell,
        priority: u8,
        to_centre: f64,
        /// 行落入该单元的区域。
        areas: Vec<u32>,
    }
    let mut cells: HashMap<(i32, i32), Best> = HashMap::new();
    for (i, (&(x, y), row)) in screen.iter().zip(&set.rows).enumerate() {
        if !(x.is_finite() && y.is_finite()) {
            continue;
        }
        let Some(kind) = kinds.get(row.kind) else { continue };
        let (gx, gy) = ((x as f64 - origin.0) / cell_px, (y as f64 - origin.1) / cell_px);
        let (cx, cy) = (gx.floor() as i32, gy.floor() as i32);
        let to_centre = (gx - (cx as f64 + 0.5)).hypot(gy - (cy as f64 + 0.5)) * cell_px;
        let best = cells.entry((cx, cy)).or_insert(Best {
            cell: Cell { row: i as u32, x, y, kind: row.kind, count: 0, mode: false, zone: None },
            priority: u8::MAX,
            to_centre: f64::INFINITY,
            areas: Vec::new(),
        });
        let zone = set.zones.of_row.get(i).copied().flatten();
        match zone {
            Some(area) if !best.areas.contains(&area) => {
                best.areas.push(area);
                best.cell.count += 1;
            }
            Some(_) => {}
            None => best.cell.count += 1,
        }
        best.cell.mode |= mode.get(i).copied().unwrap_or(false);
        if kind.priority < best.priority || (kind.priority == best.priority && to_centre < best.to_centre) {
            best.cell.row = i as u32;
            best.cell.x = x;
            best.cell.y = y;
            best.cell.kind = row.kind;
            best.cell.zone = zone;
            best.priority = kind.priority;
            best.to_centre = to_centre;
        }
    }
    let mut out: Vec<(u8, Cell)> = cells
        .into_values()
        .filter(|b| visible(&b.cell))
        .map(|b| (b.priority, b.cell))
        .collect();
    out.sort_unstable_by(|a, b| {
        (a.0, a.1.y, a.1.x).partial_cmp(&(b.0, b.1.y, b.1.x)).unwrap_or(std::cmp::Ordering::Equal)
    });
    let dropped = out.len().saturating_sub(max);
    out.truncate(max);
    Decimated {
        cells: out.into_iter().map(|(_, cell)| cell).collect(),
        dropped,
    }
}

/// [`decimate`] 留下的内容与上限丢弃的内容。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Decimated {
    /// 要画出的单元，按优先级、再按 y、再按 x 排序。
    pub cells: Vec<Cell>,
    /// 被上限裁掉的单元：超出 `max` 的那些，优先级最低的先裁。
    /// 未达到上限时为零。
    pub dropped: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::MapRect;

    const KINDS: &str = r##"[
      {"category":"locations","subcategory":"extraction","zh":"撤离点","priority":0,"default":true,"color":"#35e06a"},
      {"category":"locations","subcategory":"hatch","zh":"奇袭者暗门","priority":0,"default":true,"color":"#35e06a"},
      {"category":"locations","subcategory":"locked_room","zh":"上锁的房间","priority":1,"default":true,"color":"#ff4d4d"},
      {"category":"containers","subcategory":"security_breach","zh":"保险柜","priority":2,"default":true,"color":"#ff7ad9"},
      {"category":"containers","subcategory":"base_container","zh":"容器","priority":10,"default":false,"color":"#868e96"},
      {"category":"events","subcategory":"snow_pile","zh":"雪堆","priority":10,"default":false,"color":"#e7f5ff"}]"##;

    /// 第 0–12 行被保留；`quests`、`arc` 和未知子类别被丢弃。
    const ROWS: &str = r#"{"map":"dam","fetched":1796928904.0,"pack_version":1,"rows":[
      {"id":"a","lat":0.0,"lng":0.0,"zlayers":1,"category":"locations","subcategory":"extraction","instanceName":"North Gate"},
      {"id":"b","lat":1000.0,"lng":500.0,"category":"containers","subcategory":"security_breach","lootAreas":"Vault","added_by":"MetaForge"},
      {"id":"c","lat":-10.0,"lng":0.0,"zlayers":2147483647,"category":"events","subcategory":"snow_pile","eventConditionMask":128},
      {"id":"d","lat":10.0,"lng":0.0,"category":"containers","subcategory":"base_container","eventConditionMask":0},
      {"id":"e","lat":20.0,"lng":0.0,"category":"containers","subcategory":"base_container","eventConditionMask":262144},
      {"id":"f","lat":30.0,"lng":0.0,"category":"containers","subcategory":"base_container","eventConditionMask":512},
      {"id":"g","lat":40.0,"lng":0.0,"category":"locations","subcategory":"hatch","instanceName":"North Gate","eventConditionMask":1},
      {"id":"h","lat":50.0,"lng":0.0,"category":"containers","subcategory":"security_breach","instanceName":"","lootAreas":null,"added_by":null},
      {"id":"i","lat":100.0,"lng":0.0,"category":"locations","subcategory":"locked_room"},
      {"id":"j","lat":105.0,"lng":0.0,"category":"locations","subcategory":"locked_room"},
      {"id":"k","lat":120.0,"lng":0.0,"category":"locations","subcategory":"locked_room"},
      {"id":"l","lat":200.0,"lng":0.0,"category":"locations","subcategory":"locked_room"},
      {"id":"m","lat":1000.0,"lng":0.0,"category":"events","subcategory":"snow_pile"},
      {"id":"q","lat":5.0,"lng":5.0,"category":"quests","subcategory":"deliver"},
      {"id":"r","lat":6.0,"lng":6.0,"category":"arc","subcategory":"husk"},
      {"id":"s","lat":7.0,"lng":7.0,"category":"containers","subcategory":"no_such_kind"}]}"#;

    const EXTRACTION: u16 = 0;
    const HATCH: u16 = 1;
    const BASE_CONTAINER: u16 = 4;

    fn table() -> KindTable {
        KindTable::from_json(KINDS).expect("test kind table parses")
    }

    fn set() -> MarkerSet {
        MarkerSet::from_json(ROWS, &table()).expect("test markers parse")
    }

    fn all(kinds: &KindTable) -> Vec<bool> {
        vec![true; kinds.len()]
    }

    /// 用户没有点名任何种类：每个开关都还在种类表的默认值上。
    fn none(kinds: &KindTable) -> Vec<bool> {
        vec![false; kinds.len()]
    }

    /// 世界 (0, 0) → 图像原点，世界 (1000, 1000) → 图像 (1, 1)。
    fn geo() -> Geo {
        Geo { map: MapRect { world: [0.0, 0.0, 1000.0, 1000.0], tile: [0.0, 0.0, 1.0, 1.0] }, z: 0, ox: 0.0, oy: 0.0, scale: 1.0 }
    }

    /// 稠密的 `screen` 数组：列出的行已放置，其余行未被选中。
    fn dense(set: &MarkerSet, placed: &[(usize, f32, f32)]) -> Vec<(f32, f32)> {
        let mut screen = vec![(f32::NAN, f32::NAN); set.rows.len()];
        for &(i, x, y) in placed {
            screen[i] = (x, y);
        }
        screen
    }

    fn rows_of<T: Copy>(v: &[T], f: impl Fn(&T) -> u32) -> Vec<u32> {
        v.iter().map(f).collect()
    }

    #[test]
    fn loading_keeps_the_documented_fields_and_drops_out_of_scope_rows() {
        let set = set();
        assert_eq!(set.map, "dam");
        assert_eq!(set.fetched, 1_796_928_904.0);
        assert_eq!(set.pack_version, 1);
        assert_eq!(set.rows.len(), 13, "quests, arc and unknown kinds are dropped");

        let r = &set.rows;
        assert_eq!((r[0].lat, r[0].lng, r[0].layers, r[0].kind), (0.0, 0.0, 1, EXTRACTION));
        assert_eq!((r[1].layers, r[1].kind, r[1].mask, r[1].bulk), (u32::MAX, 3, None, true));
        assert_eq!((r[2].layers, r[2].kind, r[2].mask, r[2].bulk), (2_147_483_647, 5, Some(128), false));
        assert_eq!((r[3].mask, r[4].mask, r[5].mask), (Some(0), Some(1 << 18), Some(1 << 9)));
        assert_eq!(r[6].mask, Some(1));
        assert_eq!((r[12].layers, r[12].kind, r[12].mask, r[12].bulk), (u32::MAX, 5, None, false));
        assert!(!r[7].bulk);

        // 一张字符串表：同名只存一份，缺失与空字段都是 NONE。
        assert_eq!(set.name(&r[0]), "North Gate");
        assert_eq!(r[0].name, r[6].name);
        assert_eq!(set.name(&r[1]), "");
        assert_eq!(set.name(&r[7]), "", "an empty name is absent");
        assert_eq!(set.loot(&r[1]), Some("Vault"));
        assert_eq!(set.loot(&r[0]), None);
        assert_eq!(set.loot(&r[7]), None);
        assert_eq!(r[0].name, 0, "the first interned string is index 0");
        assert_eq!(r[0].loot, NONE);
        assert_eq!(set.strings, ["North Gate", "Vault"]);
    }

    #[test]
    fn a_malformed_file_is_an_error() {
        let kinds = table();
        assert!(MarkerSet::from_json("{\"map\":\"dam\",\"rows\":[", &kinds).is_err(), "malformed JSON");
        assert!(MarkerSet::from_json("{\"map\":\"dam\"}", &kinds).is_err(), "no rows");
        assert!(MarkerSet::from_json("{\"rows\":[]}", &kinds).is_err(), "no map");
        let no_coord = r#"{"map":"dam","rows":[{"category":"locations","subcategory":"hatch","lat":1.0}]}"#;
        assert!(MarkerSet::from_json(no_coord, &kinds).is_err(), "a kept row without lng");
        let empty = MarkerSet::from_json("{\"map\":\"dam\",\"rows\":[]}", &kinds).expect("empty rows parse");
        assert!(empty.rows.is_empty());
    }

    #[test]
    fn rows_are_filtered_by_layer_kind_event_and_bulk() {
        let (kinds, set) = (table(), set());
        let mut unknown = Vec::new();
        let untouched = none(&kinds);
        let pick = |layer: u32, enabled: &[bool], bits: &[u8], bulk: bool, unknown: &mut Vec<u8>| {
            select(&set, &kinds, layer, enabled, &untouched, bits, bulk, unknown).rows
        };

        // 没有事件在进行：雪堆（寒潮）、空掩码与寒潮掩码
        // 都被隐藏；第 18 位那一行被保留。
        let sel = select(&set, &kinds, 0, &all(&kinds), &untouched, &[], true, &mut unknown);
        assert_eq!(sel.rows, [0, 1, 4, 6, 7, 8, 9, 10, 11]);
        assert_eq!(sel.mode_specific, 0);
        assert_eq!(unknown, [18]);

        assert_eq!(pick(1, &all(&kinds), &[], true, &mut unknown), [1, 4, 6, 7, 8, 9, 10, 11]);
        assert_eq!(
            pick(31, &all(&kinds), &[9], true, &mut unknown),
            [1, 4, 5, 6, 7, 8, 9, 10, 11, 12],
            "row 2's layer mask has no bit 31"
        );
        assert_eq!(pick(0, &all(&kinds), &[9], true, &mut unknown), [0, 1, 2, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!(pick(0, &all(&kinds), &[], false, &mut unknown), [0, 4, 6, 7, 8, 9, 10, 11]);
        assert_eq!(unknown, [18], "an unknown bit is reported once, however often it is met");
    }

    /// 进行中事件自带的标记即使其种类关闭也会画出，
    /// 只要没有人按名字切换过该种类。
    #[test]
    fn the_live_events_own_markers_are_drawn_although_their_kind_is_off() {
        let (kinds, set) = (table(), set());
        let mut unknown = Vec::new();
        let untouched = none(&kinds);
        let mut exits = vec![false; kinds.len()];
        exits[EXTRACTION as usize] = true;

        // 寒潮（大坝上的第 9 位）正在进行：两个雪堆和带该掩码的基地容器都在地图上，
        // 尽管只打开了撤离点。
        let sel = select(&set, &kinds, 0, &exits, &untouched, &[9], true, &mut unknown);
        assert_eq!(sel.rows, [0, 2, 5, 12]);
        assert_eq!(sel.mode_specific, 3);
        assert_eq!(sel.mode_total, 3);
        // 所有种类都打开时，同样这三行是模式自有的。
        let all_on = select(&set, &kinds, 0, &all(&kinds), &untouched, &[9], true, &mut unknown);
        assert_eq!(all_on.rows, [0, 1, 2, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!(all_on.mode_specific, 3);
        assert_eq!(all_on.mode_total, 3);

        // 用户按名字关掉的种类保持关闭；模式仍然有它那三行。
        let named = vec![true; kinds.len()];
        let sel = select(&set, &kinds, 0, &exits, &named, &[9], true, &mut unknown);
        assert_eq!(sel.rows, [0]);
        assert_eq!(sel.mode_specific, 0);
        assert_eq!(sel.mode_total, 3);

        // 事件结束：只剩撤离点，其中没有模式自有的。
        let sel = select(&set, &kinds, 0, &exits, &untouched, &[], true, &mut unknown);
        assert_eq!(sel.rows, [0]);
        assert_eq!(sel.mode_specific, 0);
        assert_eq!(sel.mode_total, 0);
        // 另一个事件在进行不会让寒潮的行出现。
        let sel = select(&set, &kinds, 0, &exits, &untouched, &[7], true, &mut unknown);
        assert_eq!(sel.rows, [0]);

        // 批量标记被关掉时始终不出现，不论是否模式自有：这些行都不是批量标记。
        let sel = select(&set, &kinds, 0, &[], &untouched, &[9], false, &mut unknown);
        assert_eq!(sel.rows, [2, 5, 12]);
        assert_eq!(unknown, [18], "only the bit-18 row reports an unknown bit");
    }

    #[test]
    fn a_bit_the_map_does_not_know_is_reported_and_keeps_the_marker() {
        let (kinds, set) = (table(), set());
        let mut unknown = Vec::new();
        assert!(select(&set, &kinds, 0, &all(&kinds), &none(&kinds), &[], true, &mut unknown).rows.contains(&4));
        assert_eq!(unknown, [18], "Pendola Pass bit 18 is in no table");

        // 第 9 位是大坝上的寒潮，Stella Montis 没有这个事件：在那里它同样是未知位。
        let mut montis = set.clone();
        montis.map = "stella-montis".to_string();
        let mut unknown = Vec::new();
        let sel = select(&montis, &kinds, 0, &all(&kinds), &none(&kinds), &[], true, &mut unknown).rows;
        assert!(sel.contains(&4) && sel.contains(&5));
        assert_eq!(unknown, [18, 9]);
    }

    #[test]
    fn an_event_only_kind_follows_its_event_not_its_mask() {
        let (kinds, set) = (table(), set());
        let mut unknown = Vec::new();
        // 第 12 行是没有掩码的雪堆：只有寒潮（大坝上的第 9 位）能让它出现。
        let with = |bits: &[u8], unknown: &mut Vec<u8>| select(&set, &kinds, 0, &all(&kinds), &none(&kinds), bits, true, unknown).rows;
        assert!(!with(&[], &mut unknown).contains(&12));
        assert!(!with(&[7], &mut unknown).contains(&12));
        assert!(with(&[9], &mut unknown).contains(&12));
        // 第 2 行是自身掩码写着夜间突袭（第 7 位）的雪堆：仍由寒潮决定。
        assert!(!with(&[7], &mut unknown).contains(&2));
        assert!(with(&[9], &mut unknown).contains(&2));
        assert_eq!(unknown, [18], "only the bit-18 row reports an unknown bit");

        // Stella Montis 没有寒潮，所以覆盖规则在那里不适用：第 12 行没有掩码，总是显示，
        // 第 2 行由自身的夜间突袭掩码决定。
        let mut montis = set.clone();
        montis.map = "stella-montis".to_string();
        let on_montis = |bits: &[u8], unknown: &mut Vec<u8>| select(&montis, &kinds, 0, &all(&kinds), &none(&kinds), bits, true, unknown).rows;
        assert!(on_montis(&[], &mut unknown).contains(&12));
        assert!(on_montis(&[7], &mut unknown).contains(&2));
        assert!(!on_montis(&[], &mut unknown).contains(&2));
    }

    #[test]
    fn projection_goes_world_to_reference_to_screen() {
        let set = set();
        let t = Similarity { scale: 2.0, tx: 10.0, ty: 20.0 };
        let mut out = vec![(1.0, 1.0); 5];
        project(&set, &geo(), &t, &[0, 1, 2], &mut out);
        assert_eq!(out.len(), 3, "out is cleared first");
        let expect = [(10.0, 20.0), (11.0, 22.0), (10.0, 19.98)];
        for (got, want) in out.iter().zip(expect) {
            assert!((got.0 - want.0 as f32).abs() < 1e-4 && (got.1 - want.1 as f32).abs() < 1e-4, "{got:?} != {want:?}");
        }
    }

    #[test]
    fn a_cell_keeps_its_lowest_priority_row_and_counts_the_rest() {
        let (kinds, set) = (table(), set());
        let screen = dense(&set, &[(0, 5.0, 5.0), (1, 6.0, 6.0), (3, 25.0, 5.0), (6, 35.0, 15.0)]);
        let cells = decimate(&set, &kinds, &screen, &[], &|_| true, 10.0, (0.0, 0.0), 100).cells;
        assert_eq!(
            cells,
            [
                Cell { row: 0, x: 5.0, y: 5.0, kind: EXTRACTION, count: 2, mode: false, zone: None },
                Cell { row: 6, x: 35.0, y: 15.0, kind: HATCH, count: 1, mode: false, zone: None },
                Cell { row: 3, x: 25.0, y: 5.0, kind: BASE_CONTAINER, count: 1, mode: false, zone: None },
            ],
            "priority first, then position; rows that are not selected are not counted"
        );

        // 同一单元内优先级相同：由离单元中心 (5, 5) 更近的行代表它。
        let tie = dense(&set, &[(1, 1.0, 1.0), (7, 8.0, 8.0)]);
        let cells = decimate(&set, &kinds, &tie, &[], &|_| true, 10.0, (0.0, 0.0), 100).cells;
        assert_eq!(cells, [Cell { row: 7, x: 8.0, y: 8.0, kind: 3, count: 2, mode: false, zone: None }]);

        let empty = decimate(&set, &kinds, &dense(&set, &[]), &[], &|_| true, 10.0, (0.0, 0.0), 100).cells;
        assert!(empty.is_empty());
    }

    #[test]
    fn the_cap_keeps_the_lowest_priorities_and_visibility_drops_cells() {
        let (kinds, set) = (table(), set());
        let screen = dense(&set, &[(0, 5.0, 5.0), (1, 6.0, 6.0), (3, 25.0, 5.0), (6, 35.0, 15.0)]);
        let capped = decimate(&set, &kinds, &screen, &[], &|_| true, 10.0, (0.0, 0.0), 2).cells;
        assert_eq!(rows_of(&capped, |c| c.row), [0, 6], "the two exits outrank the container");

        let shown = decimate(&set, &kinds, &screen, &[], &|c: &Cell| c.x < 30.0, 10.0, (0.0, 0.0), 100).cells;
        assert_eq!(rows_of(&shown, |c| c.row), [0, 3]);
        assert!(decimate(&set, &kinds, &screen, &[], &|_| false, 10.0, (0.0, 0.0), 100).cells.is_empty());
    }

    #[test]
    fn a_pan_moves_the_cells_with_the_map() {
        let (kinds, set) = (table(), set());
        // 两个保险箱相距 5 px：10 px 网格的一个单元，由靠右的那个代表。
        let screen = dense(&set, &[(1, 2.0, 5.0), (7, 7.0, 5.0)]);
        let before = decimate(&set, &kinds, &screen, &[], &|_| true, 10.0, (0.0, 0.0), 100).cells;
        assert_eq!(before, [Cell { row: 7, x: 7.0, y: 5.0, kind: 3, count: 2, mode: false, zone: None }]);

        // 地图向右移动 5 px。固定在屏幕上的网格此时在两行之间有一条单元边界，
        // 两个都会画出。
        let moved = dense(&set, &[(1, 7.0, 5.0), (7, 12.0, 5.0)]);
        let fixed = decimate(&set, &kinds, &moved, &[], &|_| true, 10.0, (0.0, 0.0), 100).cells;
        assert_eq!(rows_of(&fixed, |c| c.row), [1, 7]);

        // 锚定在地图上，地图同样移动了 5 px：
        // 还是同一个单元、同一行，只是靠右了 5 px。
        let after = decimate(&set, &kinds, &moved, &[], &|_| true, 10.0, (5.0, 0.0), 100).cells;
        assert_eq!(after, [Cell { row: 7, x: 12.0, y: 5.0, kind: 3, count: 2, mode: false, zone: None }]);
    }

    /// 寒潮正在进行且只打开了撤离点：第 2、5、12 行是模式自有的。
    #[test]
    fn a_cell_is_the_modes_when_any_row_in_it_is() {
        let (kinds, set) = (table(), set());
        let mut unknown = Vec::new();
        let mut exits = vec![false; kinds.len()];
        exits[EXTRACTION as usize] = true;
        let sel = select(&set, &kinds, 0, &exits, &none(&kinds), &[9], true, &mut unknown);
        assert_eq!(sel.rows, [0, 2, 5, 12]);
        assert_eq!(sel.own, [false, true, true, true], "one flag per kept row, in row order");

        let mut mode = vec![false; set.rows.len()];
        for (&row, &own) in sel.rows.iter().zip(&sel.own) {
            mode[row as usize] = own;
        }
        // 第 0 行（撤离点）与第 2 行（雪堆，模式自有）在同一单元：由撤离点代表它，
        // 而该单元属于模式，因为其中一行是模式自有的。
        let screen = dense(&set, &[(0, 5.0, 5.0), (2, 6.0, 6.0)]);
        let cells = decimate(&set, &kinds, &screen, &mode, &|_| true, 10.0, (0.0, 0.0), 100).cells;
        assert_eq!(cells, [Cell { row: 0, x: 5.0, y: 5.0, kind: EXTRACTION, count: 2, mode: true, zone: None }]);
        // 两个撤离点，没有模式自有的行：不属于模式。
        let screen = dense(&set, &[(0, 5.0, 5.0), (6, 6.0, 6.0)]);
        let cells = decimate(&set, &kinds, &screen, &mode, &|_| true, 10.0, (0.0, 0.0), 100).cells;
        assert_eq!(cells, [Cell { row: 0, x: 5.0, y: 5.0, kind: EXTRACTION, count: 2, mode: false, zone: None }]);
        // 未被选中的行的标志会被忽略：第 12 行不在这里的屏幕上。
        let screen = dense(&set, &[(12, 5.0, 5.0)]);
        let cells = decimate(&set, &kinds, &screen, &mode, &|_| true, 10.0, (0.0, 0.0), 100).cells;
        assert_eq!(cells, [Cell { row: 12, x: 5.0, y: 5.0, kind: 5, count: 1, mode: true, zone: None }]);
    }
}
