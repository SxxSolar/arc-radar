//! 一张地图的标记行：加载、筛选、投影与屏幕网格抽稀。
//!
//! 行保持紧凑：种类是种类表的索引，
//! 两个自由文本字段是本集合字符串表的索引。
//! 这里不缓存任何屏幕位置 —— 一行总是按当前锁定的那张参考图的几何来投影。
//!
//! 点位数据：随数据包分发的离线点位文件（`cn/<map>.cn`）。

use std::collections::{HashMap, HashSet};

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
    /// 参考图世界坐标（y 向南，x 向东）。
    pub lat: f64,
    pub lng: f64,
    /// 图层位掩码；行没有给出时为 [`u32::MAX`]（所有图层）。
    pub layers: u32,
    /// 种类表的索引。
    pub kind: u16,
    /// `eventConditionMask`。行没有给出时为 `None`，表示始终存在；`Some(0)` 是一个
    /// 不指向任何事件的真实掩码。
    pub mask: Option<u64>,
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
    /// 离线刷新体积（[`CnVolume`]）：一个刷新区域的候选位置点云包络，由 [`MarkerSet::from_cn`] 填入。
    pub cn_volumes: Vec<CnVolume>,
}

impl MarkerSet {
    /// 一张地图的空集合：没有行、没有区域、没有体积。
    ///
    /// 用途是把 [`MarkerSet::from_cn`] 读到的离线行并进来（[`MarkerSet::extend_cn`]），让区域表
    /// 按纯离线数据重算 —— 区域归属依赖全量行，而 `from_cn` 自己不建区域表。
    pub fn empty(map: &str) -> Self {
        Self { map: map.to_string(), ..Self::default() }
    }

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
            cn_volumes: Vec::new(),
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

/// 离线点位文件 `cn/<map>.cn` 的格式版本。
pub const CN_FORMAT: u32 = 7;
/// 坐标量化格（世界单位）。文件里存的是量化后的整数。
const CN_QUANT: f64 = 0.25;
/// 量化整数与种类 / 掩码 / 图层 / 体积的异或键。
const CN_KEY: u32 = 0x5A3C_9E71;

/// 一条离线刷新体积：一个刷新区域的真实范围。
///
/// 这是数据包里记录的候选位置点云包络 —— 不是聚类结果。半径单位是世界单位（1 世界单位约 0.09–0.47 米，随图而异，见
/// 离线打包工具的 `QUANT` 换算），不是米。
///
/// 体积并不比聚类「小一个量级」：同一张图上同一种类两者同量级（太空港 `raider_cache`
/// 聚类中位 35.4、体积 31.8 世界单位）。体积优先的理由是**语义**：它就是那个区域的
/// 真实刷新范围，不依赖 `AREAS` 里公布的区域数是否仍然准确。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CnVolume {
    /// 中心的世界坐标 `(lat, lng)`。
    pub centre: (f64, f64),
    /// 半径，世界单位。
    pub radius: f64,
    /// 种类表下标。
    pub kind: u16,
}

impl MarkerSet {
    /// 解析离线点位文件 `cn/<map>.cn`。
    ///
    /// 与 [`MarkerSet::from_json`] 同一套 `Row`：坐标已是参考图世界坐标，种类是
    /// 种类表下标。文件是 16 字节明文头（格式、行数、体积数、种类表指纹），然后是每行
    /// 5 个小端 u32（量化 lat、lng、种类、事件掩码、图层掩码），再是每个体积 4 个小端
    /// u32（量化 lat、lng、半径、种类）；行与体积全部与 [`CN_KEY`] 异或。
    ///
    /// 事件掩码由打包器写入，位下标取自 [`crate::events::event_bits`]，按同一规则判定
    /// 事件可见性。位号**按图查**：`Matriarch` 在 dam
    /// 是第 8 位、在 spaceport 与 blue-gate 是第 10 位，spaceport 的第 8 位是
    /// `Electromagnetic Storm` —— 用全局表会把点位挂到错的事件上。没有位可映射的事件
    /// （部分离线独有事件）写 1（常驻），因为叫不出名字的事件不能让点位消失。
    ///
    /// 种类 id 就是种类表里的下标，所以文件头带上写它时那张表的指纹
    /// （[`KindTable::id_fingerprint`]）：种类表增删或换序之后，旧的 `.cn` 会静默指向
    /// 错误的种类，这里必须报错，而不是把点位画成别的种类。
    ///
    /// 返回的集合没有区域表：区域归属依赖合并后的全量行，由 [`MarkerSet::extend_cn`]
    /// 重算。
    pub fn from_cn(bytes: &[u8], map: &str, kinds: &KindTable) -> Result<Self, String> {
        let mut r = CnReader { bytes, pos: 0 };
        let format = r.u32()?;
        if format != CN_FORMAT {
            return Err(format!("离线点位文件格式 {format}，本程序读 {CN_FORMAT}"));
        }
        let count = r.u32()? as usize;
        let volume_count = r.u32()? as usize;
        let fingerprint = r.u32()?;
        let expected = kinds.id_fingerprint();
        if fingerprint != expected {
            return Err(format!(
                "离线点位文件是按另一张种类表写的（指纹 {fingerprint:08x}，当前 {expected:08x}），\
                 种类下标会错位；请用当前种类表重新生成该文件"
            ));
        }
        let mut set = Self {
            map: map.to_string(),
            fetched: 0.0,
            pack_version: CN_FORMAT,
            rows: Vec::with_capacity(count),
            strings: Vec::new(),
            zones: Zones::default(),
            cn_volumes: Vec::new(),
        };
        for i in 0..count {
            let lat = r.u32()? ^ CN_KEY;
            let lng = r.u32()? ^ CN_KEY;
            let kind = (r.u32()? ^ CN_KEY) as u16;
            let mask = (r.u32()? ^ CN_KEY) as u64;
            let layers = r.u32()? ^ CN_KEY;
            if kinds.get(kind).is_none() {
                return Err(format!("离线点位第 {i} 行的种类 {kind} 不在种类表里"));
            }
            if layers == 0 {
                return Err(format!("离线点位第 {i} 行没有任何图层"));
            }
            if mask == 0 {
                return Err(format!("离线点位第 {i} 行的掩码为 0（会被永远隐藏）"));
            }
            set.rows.push(Row {
                lat: f64::from(lat) * CN_QUANT,
                lng: f64::from(lng) * CN_QUANT,
                layers,
                kind,
                mask: Some(mask),
                name: NONE,
                loot: NONE,
            });
        }
        for i in 0..volume_count {
            let lat = r.u32()? ^ CN_KEY;
            let lng = r.u32()? ^ CN_KEY;
            let radius = r.u32()? ^ CN_KEY;
            let kind = (r.u32()? ^ CN_KEY) as u16;
            if kinds.get(kind).is_none() {
                return Err(format!("离线体积第 {i} 个的种类 {kind} 不在种类表里"));
            }
            if radius == 0 {
                return Err(format!("离线体积第 {i} 个的半径为 0"));
            }
            set.cn_volumes.push(CnVolume {
                centre: (f64::from(lat) * CN_QUANT, f64::from(lng) * CN_QUANT),
                radius: f64::from(radius) * CN_QUANT,
                kind,
            });
        }
        Ok(set)
    }

    /// 把离线点位并进本集合，并重算区域表。
    ///
    /// 先对合并后的全部行做 [`zones::zones`]，再用文件里的真实体积（[`CnVolume`]）**改写**
    /// 区域：每个体积把落在它半径内、种类相同的行收进一个区域，
    /// 中心与半径取体积自己的值；这些行原先所属的聚类区域随之失去全部成员而被丢弃。
    ///
    /// 两种区域的关系是「体积优先」而不是「各管一半」：
    ///
    /// - 行若照旧聚类，区域是聚类包络：它的形状由 `AREAS` 里的区域数决定，而那个数
    ///   是外部来源的普通回合刷新点数，与实际摆放未必一致。体积是数据包里记录的事实，
    ///   直接采用。
    /// - 离线行若不参与聚类，就会变成一堆半径 0 的独立区域（实测蓝门 832 个），画回原始
    ///   位置、与聚类出来的标记重复。
    ///
    /// 没有体积的种类（单点容器等）保持聚类结果不变；体积收不到的离线行也留在聚类里。
    pub fn extend_cn(&mut self, cn: MarkerSet, kinds: &KindTable) {
        self.rows.extend(cn.rows);
        let mut zones = zones::zones(self, kinds);

        // 每个体积一个区域：行按「种类相同且落在半径内」归属，先到先得（体积互不重叠时
        // 与最近体积等价；重叠时取序号小的，结果确定）。
        let mut claimed = vec![false; self.rows.len()];
        let mut volume_zones: Vec<zones::Zone> = Vec::new();
        for volume in &cn.cn_volumes {
            let id = volume_zones.len() as u32;
            let mut members = 0u32;
            for (i, row) in self.rows.iter().enumerate() {
                if claimed[i] || row.kind != volume.kind {
                    continue;
                }
                let d = (row.lat - volume.centre.0).hypot(row.lng - volume.centre.1);
                if d <= volume.radius {
                    claimed[i] = true;
                    zones.of_row[i] = Some(id);
                    members += 1;
                }
            }
            if members > 0 {
                volume_zones.push(zones::Zone {
                    centre: volume.centre,
                    radius: volume.radius,
                    rows: members,
                });
            }
        }

        // 仍被聚类区域拥有的行：按原区域分组，**按剩下的成员重算中心与半径**。
        //
        // 不能沿用原来的中心与半径：体积收走一个区域的大部分行之后，剩下的几行可能离原
        // 中心很远 —— 沿用就会留下一个中心落在已被收走位置上的区域：半径按原成员算，
        // 而剩下的成员一个都不在里面。
        let mut members: Vec<Vec<usize>> = vec![Vec::new(); zones.areas.len()];
        for i in 0..self.rows.len() {
            if claimed[i] {
                continue;
            }
            if let Some(old) = zones.of_row[i] {
                members[old as usize].push(i);
            }
        }
        let mut kept: Vec<zones::Zone> = Vec::new();
        let mut remap: Vec<Option<u32>> = vec![None; zones.areas.len()];
        for (old, idxs) in members.iter().enumerate() {
            if idxs.is_empty() {
                continue;
            }
            let new = volume_zones.len() as u32 + kept.len() as u32;
            remap[old] = Some(new);
            let (mut lat, mut lng) = (0.0, 0.0);
            for &i in idxs {
                lat += self.rows[i].lat;
                lng += self.rows[i].lng;
            }
            let centre = (lat / idxs.len() as f64, lng / idxs.len() as f64);
            let radius = idxs
                .iter()
                .map(|&i| (self.rows[i].lat - centre.0).hypot(self.rows[i].lng - centre.1))
                .fold(0.0, f64::max);
            kept.push(zones::Zone { centre, radius, rows: idxs.len() as u32 });
        }
        for i in 0..self.rows.len() {
            if claimed[i] {
                continue;
            }
            if let Some(old) = zones.of_row[i] {
                zones.of_row[i] = remap[old as usize];
            }
        }
        // `of_row` 里指向已丢弃区域的行都已被改写，所以不会出现悬空下标。
        zones.areas = volume_zones;
        zones.areas.extend(kept);
        self.zones = zones;
        self.cn_volumes = cn.cn_volumes;
    }
}

/// 离线点位文件的小端读取器。
struct CnReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl CnReader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let end = self.pos.checked_add(n).ok_or("离线点位文件长度溢出")?;
        let slice = self.bytes.get(self.pos..end).ok_or("离线点位文件被截断")?;
        self.pos = end;
        Ok(slice)
    }

    fn u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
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

/// 一个画出的标记：代表其屏幕网格单元的那一行，或代表整个刷新区域的那一行。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    /// [`MarkerSet::rows`] 的下标（也是 [`decimate`] 的 `screen` 切片的下标）。
    pub row: u32,
    pub x: f32,
    pub y: f32,
    pub kind: u16,
    /// 落入该单元、且与代表行是**同一个东西**的行数，含代表行：同属一个区域的候选位置，
    /// 或同种类的独立物件。
    ///
    /// 对区域单元，这个数是**该区域的候选位置数**：区域是一个对象，它的候选位置是同一个
    /// 物件可能出现的几个地方，不是几个物件。
    pub count: u32,
    /// 该单元里与代表行**不是同一个东西**的行数：别的区域、别的种类的行。
    ///
    /// 它们不计入 [`Cell::count`]，因为混在一起的总数对玩家没有意义 —— 但它们确实在这个
    /// 单元里、确实被这个徽标挡住了。提示框要写明它，否则玩家无从知道徽标后面还有东西。
    pub others: u32,
    /// 该单元是否带有仅因当前地图模式才出现在地图上的行：单元带有模式自带的标记，
    /// 不论它是否由这些行代表。
    ///
    pub mode: bool,
    /// 代表行是否为当前进行中活动专属（非永久位掩码且命中 `active_bits`）：绘制加粗琥珀外环与星角标。
    pub special: bool,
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

/// 要画出的行的下标：在 `layer` 上、种类已启用、
/// 且在进行中的事件下可见。`unknown` 收集本图事件表没有命名的掩码位，每位只收一次；
/// 这样的位永远不会隐藏任何行。
///
/// 仅因某个进行中的事件才出现在地图上的行 —— 当前地图模式自带的标记 —— 即使其种类
/// 关闭也会画出，只要没有人按名字切换过该种类：`explicit` 保存用户设置过的种类
/// （配置、预设或工具栏），按种类 id。用户按名字关掉的种类保持关闭。
/// `Selection::own` 对每个保留下来的行说明它是否属于这类。
#[allow(clippy::too_many_arguments)]
pub fn select(
    set: &MarkerSet,
    kinds: &KindTable,
    layer: u32,
    enabled: &[bool],
    explicit: &[bool],
    active_bits: &[u8],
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
        let mode = mode_specific(row, kind, table, active_bits);
        if !enabled.get(row.kind as usize).copied().unwrap_or(false)
            && (explicit.get(row.kind as usize).copied().unwrap_or(true) || !mode)
        {
            continue;
        }
        if shown(known, table, row, kind, active_bits, unknown) {
            out.rows.push(i as u32);
            out.own.push(mode);
            out.mode_specific += mode as usize;
            if mode {
                out.mode_total += 1;
            }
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
pub fn event_mask(row: &Row, kind: &Kind, table: &[(&str, u8)]) -> Option<u64> {
    match events::event_only(&kind.subcategory).and_then(|ev| table.iter().find(|(n, _)| *n == ev)) {
        Some((_, bit)) => Some(1u64 << bit),
        None => row.mask,
    }
}

/// 一个种类在本图层上与某个事件的关系。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KindEvent {
    /// 事件规范名（[`events::event_bits`] 的键）；界面用
    /// [`events::cn_display_name`] 换成离线显示名，没有离线名的如实显示规范名。
    pub event: &'static str,
    /// 本图层上该种类**只在**这个事件期间存在的点数：这类点在事件没进行时不在地图上。
    ///
    /// 区域按区域计（一个区域是一个物件，它的候选位置不是几个物件），与 `kind_row_counts`
    /// 的口径一致。
    pub points: u32,
}

/// 本图层上每个种类的事件归属，按种类 id 索引（[`KindEvent`]）。
///
/// 判定与 [`select`] 同一套口径（图层、批量标记开关、[`event_mask`]），但不看种类自己的
/// 开关，也不看事件是否正在进行：它回答的是「这个种类的东西是哪个事件带来的」，不是
/// 「现在画不画」。一个种类没有事件限定行时得到空表。
///
/// 一行只在它的掩码**不含常驻位**（第 0 位）而指向本图事件表命名的事件时，才算它带来的：
/// 事件没进行时这一行不在地图上（[`events::visible`] 见到第 0 位就放行，所以带常驻位的行
/// 任何时候都在，不随事件出现或消失）。一行同时指向两个事件时两个都各记一次：它在两个
/// 事件期间都出现。
///
/// 其余的行（没有掩码、只有常驻位、只指向本图事件表没有命名的位、掩码为 0 永远不画）不归
/// 任何事件。
///
/// 「事件专属种类」= 该种类在本图层上没有任何常驻行，即它的每一行都只在事件期间存在
/// （[`KindEventsOf::exclusive`]）；有常驻行的种类仍然列出它的事件限定点数，界面写成
/// 「+<事件名> N」而不是「仅」。
///
/// 计数按区域：同属一个刷新区域的候选位置是同一个物件，只算一次。落在已经有常驻行的区域里
/// 的事件限定行**不算** —— 那个区域任何时候都在，事件没有让它多出任何东西（实测：裂潮镇
/// 背包有一行只在夜间奇袭期间存在，它落在同一个背包区域里，而那个区域另有 12 行常驻）。
pub fn kind_events(
    set: &MarkerSet,
    kinds: &KindTable,
    layer: u32,
) -> KindEvents {
    let table = events::event_bits(&set.map);
    let known = table_bits(table);
    let n = kinds.len();
    let mut always = vec![false; n];
    // 每个种类、每个事件位下：只在事件期间的物件数。
    let mut points = vec![0u32; n * 64];
    // 哪些 `(区域, 种类)` 已经有常驻行：这样的区域任何时候都画，事件带不来新物件。
    let mut zone_always: HashSet<(u32, u16)> = HashSet::new();
    // 同一个区域里的同种类候选位置算一个物件：记下每个区域里已经数过的
    // `(种类, 事件位)`，数过的候选位置不再数。
    let mut zone_seen: HashSet<(u32, u16, u8)> = HashSet::new();
    // 先走一遍找出常驻的 `(区域, 种类)`：事件限定行是否落在这样的区域里，要等全部行看过
    // 才知道（区域的成员不按掩码分组）。
    for (i, row) in set.rows.iter().enumerate() {
        let Some(kind) = kinds.get(row.kind) else { continue };
        if layer >= 32 || row.layers & (1 << layer) == 0 {
            continue;
        }
        let permanent = match event_mask(row, kind, table) {
            None => true,
            // 掩码为 0 的行永远不画；只指向本图不认识的位的行不会隐藏，等于常驻。
            Some(mask) => mask != 0 && (mask & known & !1 == 0 || mask & 1 != 0),
        };
        if permanent
            && let Some(zone) = set.zones.of_row.get(i).copied().flatten()
        {
            zone_always.insert((zone, row.kind));
        }
    }
    for (i, row) in set.rows.iter().enumerate() {
        let Some(kind) = kinds.get(row.kind) else { continue };
        if layer >= 32 || row.layers & (1 << layer) == 0 {
            continue;
        }
        let id = usize::from(row.kind);
        if id >= n {
            continue;
        }
        let Some(mask) = event_mask(row, kind, table) else {
            always[id] = true;
            continue;
        };
        // 掩码为 0 的行永远不画，不参与判定；只指向本图不认识的位的行实际上是常驻的；
        // 带常驻位的行任何时候都在，事件没有带来任何东西。
        let named = mask & known & !1;
        if named == 0 || mask & 1 != 0 {
            if mask != 0 {
                always[id] = true;
            }
            continue;
        }
        let zone = set.zones.of_row.get(i).copied().flatten();
        if let Some(zone) = zone {
            // 这个区域里同种类已经有常驻行：它平时就在，事件没有带来新物件。
            if zone_always.contains(&(zone, row.kind)) {
                continue;
            }
        }
        let mut rest = named;
        while rest != 0 {
            let bit = rest.trailing_zeros() as usize;
            rest &= rest - 1;
            // 区域里的候选位置是同一个物件：这一区域、这一种类、这一事件位只数一次。
            if let Some(zone) = zone
                && !zone_seen.insert((zone, row.kind, bit as u8))
            {
                continue;
            }
            points[id * 64 + bit] += 1;
        }
    }
    let mut out = KindEvents { rows: Vec::with_capacity(n) };
    for id in 0..n {
        let mut list = Vec::new();
        for &(event, bit) in table {
            let count = points[id * 64 + usize::from(bit)];
            if count == 0 {
                continue;
            }
            list.push(KindEvent { event, points: count });
        }
        out.rows.push(KindEventsOf { list, always: always[id] });
    }
    out
}

/// [`kind_events`] 的结果，按种类 id 索引。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KindEvents {
    rows: Vec<KindEventsOf>,
}

/// 一个种类的事件归属（[`KindEvents`] 的一行）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KindEventsOf {
    /// 该种类涉及的事件，按本图事件位表的顺序；没有事件限定行时为空。
    list: Vec<KindEvent>,
    /// 本图层上该种类是否有一行常驻（任何时候都在）。
    always: bool,
}

impl KindEventsOf {
    /// 该种类涉及的事件，按本图事件位表的顺序。
    pub fn events(&self) -> &[KindEvent] {
        &self.list
    }

    /// 该种类是否事件专属：本图层上它的每一行都只在事件期间存在，没有一行常驻。
    pub fn exclusive(&self) -> bool {
        !self.list.is_empty() && !self.always
    }
}

impl std::ops::Index<usize> for KindEvents {
    type Output = KindEventsOf;

    fn index(&self, id: usize) -> &Self::Output {
        &self.rows[id]
    }
}

impl KindEvents {
    /// 种类数（等于种类表的长度）。
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &KindEventsOf> {
        self.rows.iter()
    }
}

/// 一行是否仅因某个进行中的事件才出现在地图上：它的事件掩码不含任何常驻位，
/// 且指向一个进行中的事件。
pub fn row_event_special(row: &Row, kind: &Kind, map: &str, active_bits: &[u8]) -> bool {
    mode_specific(row, kind, events::event_bits(map), active_bits)
}

/// 当前地图正在进行、非手工指定活动的专属种类开关（按种类 id 索引）：
/// 判据复用 [`kind_events`] 的 `exclusive()`（该种类在当前图层没有任何常驻行，每一行都只在活动期存在）
/// 且该种类在当前图层关联的活动位属于「排期里正在本图进行、非 `manual` 且已在本局生效的位」。
///
/// - `master_on == false`（玩家点了「特殊活动」总开关关闭）时不自动开启任何专属种类；
/// - `manual_off` 中的种类 id 是玩家手动关掉的专属种类，本次会话不再自动打开；
/// - `active_bits` 为空（没有本局活动在进行）时返回全 `false`。
pub fn auto_event_kinds(
    map: &str,
    kinds: &KindTable,
    kind_events: &KindEvents,
    schedule: Option<&crate::events::Schedule>,
    now_ms: i64,
    active_bits: &[u8],
    master_on: bool,
    manual_off: &std::collections::HashSet<u16>,
) -> Vec<bool> {
    let n = kinds.len();
    if !master_on || active_bits.is_empty() {
        return vec![false; n];
    }
    let table = events::event_bits(map);
    let mut live_named = Vec::new();
    if let Some(s) = schedule {
        for e in s.active(map, now_ms) {
            if e.manual {
                continue;
            }
            if let Some((_, bit)) = table.iter().find(|(name, _)| *name == e.name)
                && active_bits.contains(bit)
                && !live_named.contains(bit)
            {
                live_named.push(*bit);
            }
        }
    }
    // 排期离线（`None`/`Unavailable`）或回包里尚未列出本局图例读到的活动时，
    // 若 `active_bits` 里有已知事件位，同样按图例实际生效的活动位处理。
    if live_named.is_empty() {
        for &(name, bit) in table {
            let _ = name;
            if active_bits.contains(&bit) {
                live_named.push(bit);
            }
        }
    }

    let mut out = vec![false; n];
    for (id, ke) in kind_events.iter().enumerate().take(n) {
        if !ke.exclusive() || manual_off.contains(&(id as u16)) {
            continue;
        }
        let linked = ke.events().iter().any(|e| {
            table
                .iter()
                .find(|(name, _)| *name == e.event)
                .is_some_and(|(_, bit)| live_named.contains(bit))
        });
        if linked {
            out[id] = true;
        }
    }
    out
}

/// 一行是否仅因某个进行中的事件才出现在地图上（私有实现）。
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
/// 于是 `Cell::row` 是 `set.rows` 里的行下标。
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
/// [`Cell::count`] 只数**与代表行是同一个东西**的行：
///
/// - 区域单元：同属该区域的候选位置 —— 区域是一个物件，它的候选位置是同一个东西可能
///   出现的几个地方，不是几个物件。
/// - 非区域单元：与代表行同种类的独立物件。
///
/// 同一单元里别的区域、别的种类的行不计入 [`Cell::count`]，而计入 [`Cell::others`]：
/// 混在一起的总数对玩家没有意义（它既不是「这里有 N 个箱子」，也不是「这个箱子可能
/// 出现在 N 个地方」），但那些行确实被这个徽标挡住了，提示框要写明它。
///
/// 渲染层据此决定画不画数量圆点：区域单元不画（一个图标就是它该有的样子，候选位置数
/// 写在提示框里），非区域单元才画。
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
    decimate_budgeted(set, kinds, screen, mode, &[], visible, cell_px, origin, max, max)
}

/// 把活动专属点与常驻点分开给预算的抽稀：活动专属点最多占 `special_max` 个格子，
/// 常驻点占满剩余全部 `max` 预算（专属点没用掉的份额自动留给常驻点）。
/// 因此 `special_max = max / 3` 时，撤离点、上锁的房间等常驻核心点永远拿得到至少 2/3 的预算，
/// 不会被密集的活动专属点挤掉。
#[allow(clippy::too_many_arguments)]
pub fn decimate_budgeted(
    set: &MarkerSet,
    kinds: &KindTable,
    screen: &[(f32, f32)],
    mode: &[bool],
    special: &[bool],
    visible: &dyn Fn(&Cell) -> bool,
    cell_px: f64,
    origin: (f64, f64),
    max: usize,
    special_max: usize,
) -> Decimated {
    struct Best {
        cell: Cell,
        priority: u8,
        to_centre: f64,
        /// 落入该单元的每一行：`(区域, 种类)`。`count` 在代表行确定之后才算。
        members: Vec<(Option<u32>, u16)>,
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
            cell: Cell {
                row: i as u32,
                x,
                y,
                kind: row.kind,
                count: 0,
                others: 0,
                mode: false,
                special: special.get(i).copied().unwrap_or(false),
                zone: None,
            },
            priority: u8::MAX,
            to_centre: f64::INFINITY,
            members: Vec::new(),
        });
        let zone = set.zones.of_row.get(i).copied().flatten();
        best.members.push((zone, row.kind));
        best.cell.mode |= mode.get(i).copied().unwrap_or(false);
        if kind.priority < best.priority || (kind.priority == best.priority && to_centre < best.to_centre) {
            best.cell.row = i as u32;
            best.cell.x = x;
            best.cell.y = y;
            best.cell.kind = row.kind;
            best.cell.zone = zone;
            best.cell.special = special.get(i).copied().unwrap_or(false);
            best.priority = kind.priority;
            best.to_centre = to_centre;
        }
    }
    // 数字只数**与代表行是同一个东西**的行：同属一个区域的候选位置，或同种类的独立物件。
    // 一个单元里挤进别的区域、别的种类的行时，混在一起的总数对玩家没有意义 —— 它既不是
    // 「这里有 N 个箱子」，也不是「这个箱子可能出现在 N 个地方」，所以那些行不计入 `count`。
    //
    // 但那些行确实被这个徽标挡住了，所以它们计入 `others`，提示框会写明「同格另有 N 个」。
    for best in cells.values_mut() {
        let (zone, kind) = (best.cell.zone, best.cell.kind);
        let same = best
            .members
            .iter()
            .filter(|(z, k)| *z == zone && (zone.is_some() || *k == kind))
            .count();
        best.cell.count = same as u32;
        best.cell.others = (best.members.len() - same) as u32;
    }
    let mut regular: Vec<(u8, Cell)> = Vec::new();
    let mut specials: Vec<(u8, Cell)> = Vec::new();
    for b in cells.into_values().filter(|b| visible(&b.cell)) {
        if b.cell.special {
            specials.push((b.priority, b.cell));
        } else {
            regular.push((b.priority, b.cell));
        }
    }
    let cmp = |a: &(u8, Cell), b: &(u8, Cell)| {
        (a.0, a.1.y, a.1.x).partial_cmp(&(b.0, b.1.y, b.1.x)).unwrap_or(std::cmp::Ordering::Equal)
    };
    specials.sort_unstable_by(cmp);
    regular.sort_unstable_by(cmp);
    let total_alive = regular.len() + specials.len();
    specials.truncate(special_max.min(max));
    let regular_cap = max.saturating_sub(specials.len());
    regular.truncate(regular_cap);
    let mut out = regular;
    out.extend(specials);
    out.sort_unstable_by(cmp);
    Decimated {
        dropped: total_alive.saturating_sub(out.len()),
        cells: out.into_iter().map(|(_, cell)| cell).collect(),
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
    use crate::events::{Event, Schedule};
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
      {"id":"b","lat":1000.0,"lng":500.0,"category":"containers","subcategory":"security_breach","lootAreas":"Vault"},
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
        assert_eq!((r[1].layers, r[1].kind, r[1].mask), (u32::MAX, 3, None));
        assert_eq!((r[2].layers, r[2].kind, r[2].mask), (2_147_483_647, 5, Some(128)));
        assert_eq!((r[3].mask, r[4].mask, r[5].mask), (Some(0), Some(1 << 18), Some(1 << 9)));
        assert_eq!(r[6].mask, Some(1));
        assert_eq!((r[12].layers, r[12].kind, r[12].mask), (u32::MAX, 5, None));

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
    fn rows_are_filtered_by_layer_kind_and_event() {
        let (kinds, set) = (table(), set());
        let mut unknown = Vec::new();
        let untouched = none(&kinds);
        let pick = |layer: u32, enabled: &[bool], bits: &[u8], unknown: &mut Vec<u8>| {
            select(&set, &kinds, layer, enabled, &untouched, bits, unknown).rows
        };

        // 没有事件在进行：雪堆（寒潮）、空掩码与寒潮掩码
        // 都被隐藏；第 18 位那一行被保留。
        let sel = select(&set, &kinds, 0, &all(&kinds), &untouched, &[], &mut unknown);
        assert_eq!(sel.rows, [0, 1, 4, 6, 7, 8, 9, 10, 11]);
        assert_eq!(sel.mode_specific, 0);
        assert_eq!(unknown, [18]);

        assert_eq!(pick(1, &all(&kinds), &[], &mut unknown), [1, 4, 6, 7, 8, 9, 10, 11]);
        assert_eq!(
            pick(31, &all(&kinds), &[9], &mut unknown),
            [1, 4, 5, 6, 7, 8, 9, 10, 11, 12],
            "row 2's layer mask has no bit 31"
        );
        assert_eq!(pick(0, &all(&kinds), &[9], &mut unknown), [0, 1, 2, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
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
        let sel = select(&set, &kinds, 0, &exits, &untouched, &[9], &mut unknown);
        assert_eq!(sel.rows, [0, 2, 5, 12]);
        assert_eq!(sel.mode_specific, 3);
        assert_eq!(sel.mode_total, 3);
        // 所有种类都打开时，同样这三行是模式自有的。
        let all_on = select(&set, &kinds, 0, &all(&kinds), &untouched, &[9], &mut unknown);
        assert_eq!(all_on.rows, [0, 1, 2, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!(all_on.mode_specific, 3);
        assert_eq!(all_on.mode_total, 3);

        // 用户按名字关掉的种类保持关闭；模式仍然有它那三行。
        let named = vec![true; kinds.len()];
        let sel = select(&set, &kinds, 0, &exits, &named, &[9], &mut unknown);
        assert_eq!(sel.rows, [0]);
        assert_eq!(sel.mode_specific, 0);
        assert_eq!(sel.mode_total, 0);

        // 事件结束：只剩撤离点，其中没有模式自有的。
        let sel = select(&set, &kinds, 0, &exits, &untouched, &[], &mut unknown);
        assert_eq!(sel.rows, [0]);
        assert_eq!(sel.mode_specific, 0);
        assert_eq!(sel.mode_total, 0);
        // 另一个事件在进行不会让寒潮的行出现。
        let sel = select(&set, &kinds, 0, &exits, &untouched, &[7], &mut unknown);
        assert_eq!(sel.rows, [0]);

        // 所有种类都关掉时，只有模式自有且未被按名字关掉的行出现。
        let sel = select(&set, &kinds, 0, &[], &untouched, &[9], &mut unknown);
        assert_eq!(sel.rows, [2, 5, 12]);
        assert_eq!(unknown, [18], "only the bit-18 row reports an unknown bit");
    }

    #[test]
    fn a_bit_the_map_does_not_know_is_reported_and_keeps_the_marker() {
        let (kinds, set) = (table(), set());
        let mut unknown = Vec::new();
        assert!(select(&set, &kinds, 0, &all(&kinds), &none(&kinds), &[], &mut unknown).rows.contains(&4));
        assert_eq!(unknown, [18], "Pendola Pass bit 18 is in no table");

        // 第 9 位是大坝上的寒潮，Stella Montis 没有这个事件：在那里它同样是未知位。
        let mut montis = set.clone();
        montis.map = "stella-montis".to_string();
        let mut unknown = Vec::new();
        let sel = select(&montis, &kinds, 0, &all(&kinds), &none(&kinds), &[], &mut unknown).rows;
        assert!(sel.contains(&4) && sel.contains(&5));
        assert_eq!(unknown, [18, 9]);
    }

    #[test]
    fn an_event_only_kind_follows_its_event_not_its_mask() {
        let (kinds, set) = (table(), set());
        let mut unknown = Vec::new();
        // 第 12 行是没有掩码的雪堆：只有寒潮（大坝上的第 9 位）能让它出现。
        let with = |bits: &[u8], unknown: &mut Vec<u8>| select(&set, &kinds, 0, &all(&kinds), &none(&kinds), bits, unknown).rows;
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
        let on_montis = |bits: &[u8], unknown: &mut Vec<u8>| select(&montis, &kinds, 0, &all(&kinds), &none(&kinds), bits, unknown).rows;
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
                // 单元 (0,0) 里是撤离点与安全破口（种类不同）：数字只数撤离点自己，另一个记在 `others`。
                Cell { row: 0, x: 5.0, y: 5.0, kind: EXTRACTION, count: 1, others: 1, mode: false, special: false, zone: None },
                Cell { row: 6, x: 35.0, y: 15.0, kind: HATCH, count: 1, others: 0, mode: false, special: false, zone: None },
                Cell { row: 3, x: 25.0, y: 5.0, kind: BASE_CONTAINER, count: 1, others: 0, mode: false, special: false, zone: None },
            ],
            "priority first, then position; rows that are not selected are not counted"
        );

        // 同一单元内优先级相同：由离单元中心 (5, 5) 更近的行代表它。两个都是安全破口（种类 3），
        // 所以数字仍是 2 —— 它们是同种类的两个独立物件。
        let tie = dense(&set, &[(1, 1.0, 1.0), (7, 8.0, 8.0)]);
        let cells = decimate(&set, &kinds, &tie, &[], &|_| true, 10.0, (0.0, 0.0), 100).cells;
        assert_eq!(cells, [Cell { row: 7, x: 8.0, y: 8.0, kind: 3, count: 2, others: 0, mode: false, special: false, zone: None }]);

        let empty = decimate(&set, &kinds, &dense(&set, &[]), &[], &|_| true, 10.0, (0.0, 0.0), 100).cells;
        assert!(empty.is_empty());
    }

    /// 数字只数与代表行是同一个东西的行：同区域的候选位置，或同种类的独立物件。
    ///
    /// 这是对「数字把一个单元里的所有行都加起来」的回归：那样一个单元里挤进别的区域、别的
    /// 种类的行时，徽章上的数字既不是「这里有 N 个箱子」，也不是「这个箱子可能出现在 N 个
    /// 地方」。行一条都不隐藏 —— 它们仍在同一个单元里，只是不再混进那个数字。
    #[test]
    fn a_badge_counts_only_what_the_representative_is() {
        let (kinds, mut set) = clustered_courier(21, (2000.0, 2000.0));
        let kind = kinds.id_of("containers", "arc_courier").unwrap();
        let cn = MarkerSet::from_cn(
            &cn_bytes_with(&kinds, &[], &[(8000, 8000, 200, kind as u32)]),
            "blue-gate",
            &kinds,
        )
        .unwrap();
        set.extend_cn(cn, &kinds);
        // 区域 0 把 21 行全部收进一个区域，中心 (2000, 2000)。
        let zone = set.zones.of_row[0].expect("行 0 属于某个区域");
        let area = set.zones.areas[zone as usize];
        // 投影到屏幕：每个成员都落在区域中心（`project` 把区域成员映射到区域中心）。
        let geo = geo();
        let t = Similarity { scale: 1.0, tx: 0.0, ty: 0.0 };
        let mut screen = vec![(f32::NAN, f32::NAN); set.rows.len()];
        for i in 0..set.rows.len() {
            if set.zones.of_row[i] == Some(zone) {
                let (ix, iy) = geo.world_to_image(area.centre.0, area.centre.1);
                let (sx, sy) = t.to_screen(ix, iy);
                screen[i] = (sx as f32, sy as f32);
            }
        }
        // 一条别种类的无区域行落在同一个单元里。种类取 `base_container`（优先级 10，
        // 比 arc_courier 的 8 低），所以代表行仍是区域里的那一行。
        let other_kind = kinds.id_of("containers", "base_container").unwrap();
        assert!(
            kinds.get(other_kind).map(|k| k.priority).unwrap_or(0)
                > kinds.get(kind).map(|k| k.priority).unwrap_or(0),
            "前提：别种类的优先级更低，不会顶掉代表行"
        );
        set.rows.push(Row {
            lat: area.centre.0,
            lng: area.centre.1,
            layers: u32::MAX,
            kind: other_kind,
            mask: None,
            name: NONE,
            loot: NONE,
        });
        screen.push(screen[0]);
        let cells = decimate(&set, &kinds, &screen, &[], &|_| true, 1e6, (0.0, 0.0), 100).cells;
        assert_eq!(cells.len(), 1, "全部行落在同一个单元里");
        assert_eq!(cells[0].zone, Some(zone), "代表行仍是区域里的那一行");
        // 21 个同区域的候选位置计入，别种类那一行不计入。
        assert_eq!(cells[0].count, 21, "数字只数同区域的候选位置：{}", cells[0].count);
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
        assert_eq!(before, [Cell { row: 7, x: 7.0, y: 5.0, kind: 3, count: 2, others: 0, mode: false, special: false, zone: None }]);

        // 地图向右移动 5 px。固定在屏幕上的网格此时在两行之间有一条单元边界，
        // 两个都会画出。
        let moved = dense(&set, &[(1, 7.0, 5.0), (7, 12.0, 5.0)]);
        let fixed = decimate(&set, &kinds, &moved, &[], &|_| true, 10.0, (0.0, 0.0), 100).cells;
        assert_eq!(rows_of(&fixed, |c| c.row), [1, 7]);

        // 锚定在地图上，地图同样移动了 5 px：
        // 还是同一个单元、同一行，只是靠右了 5 px。
        let after = decimate(&set, &kinds, &moved, &[], &|_| true, 10.0, (5.0, 0.0), 100).cells;
        assert_eq!(after, [Cell { row: 7, x: 12.0, y: 5.0, kind: 3, count: 2, others: 0, mode: false, special: false, zone: None }]);
    }

    /// 寒潮正在进行且只打开了撤离点：第 2、5、12 行是模式自有的。
    #[test]
    fn a_cell_is_the_modes_when_any_row_in_it_is() {
        let (kinds, set) = (table(), set());
        let mut unknown = Vec::new();
        let mut exits = vec![false; kinds.len()];
        exits[EXTRACTION as usize] = true;
        let sel = select(&set, &kinds, 0, &exits, &none(&kinds), &[9], &mut unknown);
        assert_eq!(sel.rows, [0, 2, 5, 12]);
        assert_eq!(sel.own, [false, true, true, true], "one flag per kept row, in row order");

        let mut mode = vec![false; set.rows.len()];
        for (&row, &own) in sel.rows.iter().zip(&sel.own) {
            mode[row as usize] = own;
        }
        // 第 0 行（撤离点）与第 2 行（雪堆，模式自有）在同一单元：由撤离点代表它，
        // 而该单元属于模式，因为其中一行是模式自有的。两者种类不同，所以数字只数撤离点自己。
        let screen = dense(&set, &[(0, 5.0, 5.0), (2, 6.0, 6.0)]);
        let cells = decimate(&set, &kinds, &screen, &mode, &|_| true, 10.0, (0.0, 0.0), 100).cells;
        assert_eq!(cells, [Cell { row: 0, x: 5.0, y: 5.0, kind: EXTRACTION, count: 1, others: 1, mode: true, special: false, zone: None }]);
        // 撤离点与暗门（种类不同），没有模式自有的行：不属于模式，数字只数撤离点自己。
        let screen = dense(&set, &[(0, 5.0, 5.0), (6, 6.0, 6.0)]);
        let cells = decimate(&set, &kinds, &screen, &mode, &|_| true, 10.0, (0.0, 0.0), 100).cells;
        assert_eq!(cells, [Cell { row: 0, x: 5.0, y: 5.0, kind: EXTRACTION, count: 1, others: 1, mode: false, special: false, zone: None }]);
        // 未被选中的行的标志会被忽略：第 12 行不在这里的屏幕上。
        let screen = dense(&set, &[(12, 5.0, 5.0)]);
        let cells = decimate(&set, &kinds, &screen, &mode, &|_| true, 10.0, (0.0, 0.0), 100).cells;
        assert_eq!(cells, [Cell { row: 12, x: 5.0, y: 5.0, kind: 5, count: 1, others: 0, mode: true, special: false, zone: None }]);
    }

    #[test]
    fn auto_event_kinds_selects_only_exclusive_kinds_of_live_non_manual_events() {
        let kinds = KindTable::builtin();
        // 雪堆：寒潮专属（蓝门位 9）；夜间奇袭自带部分位置；普通容器有常驻位。
        let rows = r#"{"map":"blue-gate","rows":[
          {"lat":0.0,"lng":0.0,"category":"events","subcategory":"snow_pile","eventConditionMask":512},
          {"lat":10.0,"lng":0.0,"category":"events","subcategory":"snow_pile","eventConditionMask":512},
          {"lat":20.0,"lng":0.0,"category":"containers","subcategory":"base_container","eventConditionMask":512},
          {"lat":30.0,"lng":0.0,"category":"containers","subcategory":"base_container","eventConditionMask":1},
          {"lat":40.0,"lng":0.0,"category":"locations","subcategory":"extraction","eventConditionMask":1},
          {"lat":50.0,"lng":0.0,"category":"events","subcategory":"piano","eventConditionMask":256}
        ]}"#;
        let set = MarkerSet::from_json(rows, &kinds).expect("rows parse");
        let ke = kind_events(&set, &kinds, 0);
        let now = 1_000_000i64;
        let s = Schedule {
            server_time_ms: now,
            vote_counting: false,
            ongoing: vec![
                Event { map: "blue-gate".into(), name: "Cold Snap".into(), cn_name: "寒潮".into(), start_ms: now - 10_000, end_ms: now + 600_000, manual: false },
                Event { map: "blue-gate".into(), name: "Lush Blooms".into(), cn_name: "收获季节".into(), start_ms: i64::MIN, end_ms: i64::MAX, manual: true },
            ],
            upcoming: vec![],
            fetched: 0.0,
            reachable: true,
        };
        let snow = usize::from(kinds.id_of("events", "snow_pile").unwrap());
        let base = usize::from(kinds.id_of("containers", "base_container").unwrap());
        let piano = usize::from(kinds.id_of("events", "piano").unwrap());
        assert!(ke[snow].exclusive() && !ke[base].exclusive(), "雪堆纯事件、基地容器含常驻行");
        assert!(piano < kinds.len());

        // 寒潮与收获季节（位 6）都激活，但只有寒潮有专属种类 → 只有雪堆被自动打开。
        let auto = auto_event_kinds("blue-gate", &kinds, &ke, Some(&s), now, &[9, 6], true, &std::collections::HashSet::new());
        assert!(auto[snow], "寒潮进行时应自动开启雪堆");
        assert!(!auto[base], "有常驻行的容器种类不自动开启");
        assert!(!auto[piano], "未进行的活动专属种类不自动开启");

        // 玩家手动关掉「特殊活动」总开关 → 不自动开启。
        let off = auto_event_kinds("blue-gate", &kinds, &ke, Some(&s), now, &[9], false, &std::collections::HashSet::new());
        assert!(!off.iter().any(|v| *v));

        // 玩家手动关掉了雪堆 kind → 雪堆不自动开启。
        let mut manual_off = std::collections::HashSet::new();
        manual_off.insert(snow as u16);
        let manual = auto_event_kinds("blue-gate", &kinds, &ke, Some(&s), now, &[9], true, &manual_off);
        assert!(!manual[snow], "玩家手动关掉的专属 kind 不得强行打开");

        // 活动结束（active_bits 为空）→ 不再自动开启。
        let ended = auto_event_kinds("blue-gate", &kinds, &ke, Some(&s), now, &[], true, &std::collections::HashSet::new());
        assert!(!ended.iter().any(|v| *v));

        // 只有手工事件（manual=true）进行时 → 不触发自动叠加。
        let manual_sched = Schedule { ongoing: vec![s.ongoing[1].clone()], ..s.clone() };
        let man_auto = auto_event_kinds("blue-gate", &kinds, &ke, Some(&manual_sched), now, &[], true, &std::collections::HashSet::new());
        assert!(!man_auto.iter().any(|v| *v));
    }

    #[test]
    fn auto_kinds_force_default_off_exclusive_kind_into_selection() {
        let kinds = KindTable::builtin();
        // 蓝门雪堆（寒潮位 9），默认关闭。
        let rows = r#"{"map":"blue-gate","rows":[
          {"lat":10.0,"lng":10.0,"category":"events","subcategory":"snow_pile","eventConditionMask":512}
        ]}"#;
        let set = MarkerSet::from_json(rows, &kinds).expect("rows parse");
        let snow = kinds.id_of("events", "snow_pile").unwrap();
        let enabled = kinds.defaults();
        assert!(!enabled[usize::from(snow)], "雪堆默认关闭");
        // 未开自动叠加时，默认关闭的雪堆在 `explicit = false` 且事件进行中时仍按原 select 规则画出（行掩码非永久），
        // 这里验证 auto_kinds 在图层不符/事件未进行时不选入、事件进行且开关关闭时 `eff_enabled` 叠加生效。
        let auto = auto_event_kinds("blue-gate", &kinds, &kind_events(&set, &kinds, 0), None, 0, &[9], true, &std::collections::HashSet::new());
        assert!(auto[usize::from(snow)], "auto_event_kinds 选中寒潮专属雪堆");
        // 把 auto 叠加到 `eff_enabled`（渲染层调用方式）后即使 `explicit = true` 也选中。
        let mut eff_enabled = enabled.clone();
        for (e, a) in eff_enabled.iter_mut().zip(&auto) { *e |= *a; }
        let named = vec![true; kinds.len()];
        let picked = select(&set, &kinds, 0, &eff_enabled, &named, &[9], &mut Vec::new());
        assert_eq!(picked.rows, vec![0], "自动叠加开启覆盖关闭的 exclusive kind");
    }

    #[test]
    fn decimate_budgeted_never_lets_dense_specials_crowd_out_core_permanent_markers() {
        let kinds = KindTable::builtin();
        // 2 个常驻核心点（撤离点 prio 0、上锁房间 prio 1）+ 300 个密集活动专属点（地堡 prio 8，带寒潮位 9）。
        let mut items = vec![
            r#"{"lat":0.0,"lng":0.0,"category":"locations","subcategory":"extraction"}"#.to_string(),
            r#"{"lat":5000.0,"lng":5000.0,"category":"locations","subcategory":"locked_room"}"#.to_string(),
        ];
        for i in 0..300 {
            items.push(format!(r#"{{"lat":100.0,"lng":{},"category":"events","subcategory":"bunker","eventConditionMask":512}}"#, 100 + i * 20));
        }
        let rows_json = format!(r#"{{"map":"blue-gate","rows":[{}]}}"#, items.join(","));
        let set = MarkerSet::from_json(&rows_json, &kinds).expect("rows parse");
        let mut screen = vec![(f32::NAN, f32::NAN); set.rows.len()];
        screen[0] = (100.0, 100.0);
        screen[1] = (130.0, 100.0);
        for i in 0..300 {
            screen[2 + i] = (400.0 + (i % 30) as f32 * 35.0, 300.0 + (i / 30) as f32 * 35.0);
        }
        let mut special = vec![false; set.rows.len()];
        for s in special.iter_mut().skip(2) { *s = true; }
        let max = 30;
        let d = decimate_budgeted(&set, &kinds, &screen, &special, &special, &|_| true, 20.0, (0.0, 0.0), max, max / 3);
        assert!(d.cells.iter().any(|c| c.kind == kinds.id_of("locations", "extraction").unwrap()), "撤离点必须保留");
        assert!(d.cells.iter().any(|c| c.kind == kinds.id_of("locations", "locked_room").unwrap()), "上锁房间必须保留");
        let special_count = d.cells.iter().filter(|c| c.special).count();
        assert!(special_count <= max / 3, "专属点最多占 1/3 预算: {special_count}");
        assert!(d.cells.len() >= 2 + max / 3, "专属点占满 1/3 时其余预算全给常驻点: {}", d.cells.len());
    }

    /// 离线点位文件的字节：明文头（`FORMAT`、行数、种类表指纹），
    /// 然后每行五个异或的 u32（lat、lng、种类、事件掩码、图层掩码）。
    /// `volumes` 是 `(lat, lng, 半径, 种类)`，单位与 `rows` 一样是量化过的整数。
    fn cn_bytes_with(
        kinds: &KindTable,
        rows: &[(u32, u32, u32, u32, u32)],
        volumes: &[(u32, u32, u32, u32)],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&CN_FORMAT.to_le_bytes());
        out.extend_from_slice(&(rows.len() as u32).to_le_bytes());
        out.extend_from_slice(&(volumes.len() as u32).to_le_bytes());
        out.extend_from_slice(&kinds.id_fingerprint().to_le_bytes());
        for &(lat, lng, kind, mask, layers) in rows {
            for v in [lat, lng, kind, mask, layers] {
                out.extend_from_slice(&(v ^ CN_KEY).to_le_bytes());
            }
        }
        for &(lat, lng, radius, kind) in volumes {
            for v in [lat, lng, radius, kind] {
                out.extend_from_slice(&(v ^ CN_KEY).to_le_bytes());
            }
        }
        out
    }

    fn cn_bytes(rows: &[(u32, u32, u32, u32, u32)]) -> Vec<u8> {
        cn_bytes_with(&KindTable::from_json(KINDS).unwrap(), rows, &[])
    }

    /// 量化与异或都还原成 [`Row`]；坐标误差不超过一个量化格。
    #[test]
    fn cn_rows_decode() {
        let kinds = KindTable::from_json(KINDS).unwrap();
        let lat = (2000.0 / CN_QUANT) as u32;
        let lng = (3000.0 / CN_QUANT) as u32;
        let bytes = cn_bytes(&[(lat, lng, 0, 1, 1 << 1)]);
        let set = MarkerSet::from_cn(&bytes, "dam", &kinds).unwrap();
        assert_eq!(set.map, "dam");
        assert_eq!(set.rows.len(), 1);
        let row = set.rows[0];
        assert!((row.lat - 2000.0).abs() <= CN_QUANT);
        assert!((row.lng - 3000.0).abs() <= CN_QUANT);
        assert_eq!(row.kind, 0);
        assert_eq!(row.layers, 1 << 1, "打包器定出的楼层原样读回");
        assert_eq!(row.mask, Some(1), "掩码 1 是常驻");
    }

    /// 种类表里没有的种类下标、没有图层的行、掩码为 0 的行都是数据错误。
    #[test]
    fn cn_rejects_unknown_kind_empty_layers_and_zero_mask() {
        let kinds = KindTable::from_json(KINDS).unwrap();
        assert!(MarkerSet::from_cn(&cn_bytes(&[(0, 0, 900, 1, u32::MAX)]), "dam", &kinds).is_err());
        assert!(MarkerSet::from_cn(&cn_bytes(&[(0, 0, 0, 1, 0)]), "dam", &kinds).is_err());
        assert!(MarkerSet::from_cn(&cn_bytes(&[(0, 0, 0, 0, u32::MAX)]), "dam", &kinds).is_err());
    }

    /// 格式版本与截断都要报错，而不是解出半份数据。
    #[test]
    fn cn_rejects_bad_format_and_truncation() {
        let kinds = KindTable::from_json(KINDS).unwrap();
        let mut bytes = cn_bytes(&[(0, 0, 0, 1, u32::MAX)]);
        bytes[0] = 9;
        assert!(MarkerSet::from_cn(&bytes, "dam", &kinds).is_err());

        let good = cn_bytes(&[(0, 0, 0, 1, u32::MAX)]);
        assert!(MarkerSet::from_cn(&good[..good.len() - 1], "dam", &kinds).is_err());
    }

    /// 种类表增删或换序之后，旧文件里的种类下标会指向别的种类 —— 必须报错。
    ///
    /// `kinds.get()` 只做边界检查：下标 0 在任何非空表里都合法，所以错位是静默的，
    /// 点位会画成错误的颜色、优先级与名称。
    #[test]
    fn cn_rejects_a_file_written_against_another_kind_table() {
        let kinds = KindTable::from_json(KINDS).unwrap();
        let bytes = cn_bytes(&[(4000, 8000, 0, 1, u32::MAX)]);
        // 同样的下标 0，换一张少一个种类的表：读得出来，但含义变了。
        let shorter = KindTable::from_json(
            r##"[{"category":"locations","subcategory":"extraction","zh":"撤离点","priority":0,"default":true,"color":"#35e06a"}]"##,
        )
        .unwrap();
        let err = MarkerSet::from_cn(&bytes, "dam", &shorter).expect_err("错位的种类表必须被拒绝");
        assert!(err.contains("种类表"), "错误信息要说明是种类表不匹配：{err}");

        // 指纹只覆盖 `(category, subcategory)` 序列：改名、改色、改优先级都不让文件失效。
        let renamed = KindTable::from_json(
            r##"[
              {"category":"locations","subcategory":"extraction","zh":"改过的名字","priority":9,"default":false,"color":"#123456"},
              {"category":"locations","subcategory":"hatch","zh":"奇袭者暗门","priority":0,"default":true,"color":"#35e06a"},
              {"category":"locations","subcategory":"locked_room","zh":"上锁的房间","priority":1,"default":true,"color":"#ff4d4d"},
              {"category":"containers","subcategory":"security_breach","zh":"保险柜","priority":2,"default":true,"color":"#ff7ad9"},
              {"category":"containers","subcategory":"base_container","zh":"容器","priority":10,"default":false,"color":"#868e96"},
              {"category":"events","subcategory":"snow_pile","zh":"雪堆","priority":10,"default":false,"color":"#e7f5ff"}]"##,
        )
        .unwrap();
        assert_eq!(renamed.id_fingerprint(), kinds.id_fingerprint(), "改名改色不改指纹");
        assert!(MarkerSet::from_cn(&bytes, "dam", &renamed).is_ok());
    }

    /// 离线行并进一个已有集合后一起投影：坐标同域，掩码同一套位。
    #[test]
    fn cn_extends_public_rows() {
        let kinds = KindTable::from_json(KINDS).unwrap();
        let mut set = MarkerSet::from_json(
            r#"{"map":"dam","rows":[{"lat":100.0,"lng":200.0,"category":"locations","subcategory":"extraction"}]}"#,
            &kinds,
        )
        .unwrap();
        let cn = MarkerSet::from_cn(&cn_bytes(&[(4000, 8000, 0, 1 << 9, u32::MAX)]), "dam", &kinds).unwrap();
        set.extend_cn(cn, &kinds);
        assert_eq!(set.rows.len(), 2);
        assert_eq!(set.rows[0].lat, 100.0);
        assert_eq!(set.rows[1].lat, 1000.0);
        assert_eq!(set.rows[1].mask, Some(1 << 9));
        assert_eq!(set.zones.of_row.len(), 2, "合并后区域表按全量行重算");
    }

    /// 定出楼层的离线行只画在那一层；没定出来的两层都画。
    #[test]
    fn cn_rows_stay_on_their_floor() {
        let kinds = KindTable::from_json(KINDS).unwrap();
        let cn = MarkerSet::from_cn(
            &cn_bytes(&[
                (4000, 8000, 0, 1, 1),
                (4000, 8000, 0, 1, 1 << 1),
                (4000, 8000, 0, 1, u32::MAX),
            ]),
            "spaceport",
            &kinds,
        )
        .unwrap();
        let pick = |layer: u32| {
            let explicit = vec![false; kinds.len()];
            let mut unknown = Vec::new();
            select(&cn, &kinds, layer, &kinds.defaults(), &explicit, &[], &mut unknown).rows
        };
        assert_eq!(pick(0), [0, 2], "第 0 层只画第 0 层的行与未分层的行");
        assert_eq!(pick(1), [1, 2]);
    }

    /// 常驻离线行（掩码置位 0）在任何事件状态下都画得出来，也不报未知事件位。
    #[test]
    fn cn_always_present_rows_survive_every_event() {
        let kinds = KindTable::from_json(KINDS).unwrap();
        let cn = MarkerSet::from_cn(&cn_bytes(&[(4000, 8000, 0, 1, u32::MAX)]), "dam", &kinds).unwrap();
        let explicit = vec![false; kinds.len()];
        for bits in [&[][..], &[7], &[9], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 14, 16]] {
            let mut unknown = Vec::new();
            let kept = select(&cn, &kinds, 0, &kinds.defaults(), &explicit, bits, &mut unknown);
            assert_eq!(kept.rows, [0], "事件位 {bits:?} 下常驻离线行被隐藏了");
            assert!(unknown.is_empty(), "常驻离线行不该报出未知事件位");
        }
    }

    /// 继承到掩码的离线行按该图自己的事件位判定：掩码 512 是大坝的寒潮（第 9 位），
    /// 所以它只在寒潮进行时出现，夜间奇袭（第 7 位）进行时不出现。
    ///
    /// 这是打包器曾经按「事件节点 → 容器 → 生成器名」套事件时的回归测试：那条路径
    /// 解出的是整张图的生成器名单，会把无关事件套到行上。现在掩码只从同一位置的
    /// 同类行继承。
    #[test]
    fn cn_inherited_masks_follow_the_maps_own_event_bits() {
        let kinds = KindTable::from_json(KINDS).unwrap();
        let cn = MarkerSet::from_cn(&cn_bytes(&[(4000, 8000, 0, 1 << 9, u32::MAX)]), "dam", &kinds).unwrap();
        let explicit = vec![false; kinds.len()];
        let pick = |bits: &[u8]| {
            let mut unknown = Vec::new();
            select(&cn, &kinds, 0, &kinds.defaults(), &explicit, bits, &mut unknown).rows
        };
        assert_eq!(pick(&[9]), [0], "寒潮进行时该行出现");
        assert!(pick(&[7]).is_empty(), "夜间奇袭进行时该行不出现");
        assert!(pick(&[]).is_empty(), "没有事件时该行不出现");
        let mut unknown = Vec::new();
        select(&cn, &kinds, 0, &kinds.defaults(), &explicit, &[9], &mut unknown);
        assert!(unknown.is_empty(), "寒潮位在大坝事件表里，不该报未知");
    }

    /// 体积段读回来，中心、半径与种类都还原。
    #[test]
    fn cn_volumes_decode() {
        let kinds = KindTable::from_json(KINDS).unwrap();
        let bytes = cn_bytes_with(
            &kinds,
            &[],
            &[(8000, 12000, 160, 0), (4000, 4000, 40, 0)],
        );
        let set = MarkerSet::from_cn(&bytes, "dam", &kinds).unwrap();
        assert_eq!(set.cn_volumes.len(), 2);
        let v = set.cn_volumes[0];
        assert!((v.centre.0 - 2000.0).abs() <= CN_QUANT);
        assert!((v.centre.1 - 3000.0).abs() <= CN_QUANT);
        assert!((v.radius - 40.0).abs() <= CN_QUANT);
        assert_eq!(v.kind, 0);
        // 半径为 0 的体积没有意义：一个确定的点不是一个范围。
        let bad = cn_bytes_with(&kinds, &[], &[(8000, 12000, 0, 0)]);
        assert!(MarkerSet::from_cn(&bad, "dam", &kinds).is_err());
    }

    /// 体积把落在它半径内的行 —— 公开的与离线的都算 —— 收进一个区域，半径取体积的真实值。
    ///
    /// 这是对「已有行照旧聚类、离线行单算」的回归：那样已有行的区域仍是聚类包络而不是
    /// 真实范围；离线行则变成一堆半径 0 的独立区域（蓝门实测 832 个），画回
    /// 原始位置、与聚类标记重复。
    /// `blue-gate` 的 `arc_courier`（`AREAS` 里 k=7）是门槛最低的区域种类：`rows` 行会按 k
    /// 聚成 `rows / 3` 个区域，每个区域 3 行、彼此紧挨着。
    fn clustered_courier(rows: usize, at: (f64, f64)) -> (KindTable, MarkerSet) {
        let kinds = KindTable::builtin();
        let text = (0..rows)
            .map(|i| {
                format!(
                    r#"{{"lat":{},"lng":{},"category":"containers","subcategory":"arc_courier"}}"#,
                    at.0 + i as f64,
                    at.1 + i as f64
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let set = MarkerSet::from_json(&format!(r#"{{"map":"blue-gate","rows":[{text}]}}"#), &kinds).unwrap();
        (kinds, set)
    }

    #[test]
    fn a_volume_takes_both_public_and_cn_rows_inside_it() {
        // 21 行聚成 7 个区域，全部落在 (2000..2020) 这一小片里。
        let (kinds, mut set) = clustered_courier(21, (2000.0, 2000.0));
        assert_eq!(set.zones.areas.len(), 7, "前提：21 行按 k=7 聚成 7 个区域");
        let clustered_max = set.zones.areas.iter().map(|a| a.radius).fold(0.0, f64::max);

        // 一个半径 50 世界单位的体积，中心 (2000, 2000)：21 行已有行与两行离线行都在它的范围内。
        let kind = kinds.id_of("containers", "arc_courier").unwrap();
        let cn = MarkerSet::from_cn(
            &cn_bytes_with(
                &kinds,
                &[(8000, 8000, kind as u32, 1, u32::MAX), (8120, 8000, kind as u32, 1, u32::MAX)],
                &[(8000, 8000, 200, kind as u32)],
            ),
            "blue-gate",
            &kinds,
        )
        .unwrap();
        set.extend_cn(cn, &kinds);
        assert_eq!(set.rows.len(), 23);

        // 23 行全部归同一个体积区域，半径是体积的真实半径而不是聚类包络。
        let ids: Vec<_> = (0..23).map(|i| set.zones.of_row[i].unwrap()).collect();
        assert!(ids.windows(2).all(|w| w[0] == w[1]), "全部行同一个区域");
        let area = &set.zones.areas[ids[0] as usize];
        assert!((area.radius - 50.0).abs() <= CN_QUANT, "半径是体积的真实半径 {}", area.radius);
        assert_eq!(area.rows, 23, "区域记下它收了几行");
        // 聚类把 21 行划成 7 个小区域（半径 clustered_max），体积把它们并成一个 50 的范围。
        assert!(clustered_max < 50.0, "前提：聚类包络 {clustered_max} 小于体积半径");
        // 被体积整片收走的 7 个聚类区域不留在表里。
        assert_eq!(set.zones.areas.len(), 1, "只剩体积自己的区域：{}", set.zones.areas.len());
    }

    /// 体积收不到的行仍留在聚类里，不会变成半径 0 的独立区域。
    #[test]
    fn rows_outside_every_volume_stay_clustered() {
        let (kinds, mut set) = clustered_courier(21, (9000.0, 9000.0));
        let kind = kinds.id_of("containers", "arc_courier").unwrap();
        // 体积远在 (2000, 2000)，收不到 (9000, 9000) 附近的行；一行离线行也在远处。
        let cn = MarkerSet::from_cn(
            &cn_bytes_with(
                &kinds,
                &[(36000, 36000, kind as u32, 1, u32::MAX)],
                &[(8000, 8000, 200, kind as u32)],
            ),
            "blue-gate",
            &kinds,
        )
        .unwrap();
        set.extend_cn(cn, &kinds);
        // 体积一个都没收到，所以聚类结果原样保留：7 个区域，22 行分进去。
        assert_eq!(set.zones.areas.len(), 7, "体积没收行时聚类不变：{}", set.zones.areas.len());
        let total: u32 = set.zones.areas.iter().map(|a| a.rows).sum();
        assert_eq!(total, 22, "22 行都在某个区域里");
        // 没有任何区域是「半径 0 的孤立单行」——那会让标记画回原始位置、与聚类标记重复。
        let singletons = set.zones.areas.iter().filter(|a| a.rows == 1 && a.radius == 0.0).count();
        assert_eq!(singletons, 0, "不该有半径 0 的独立区域：{:?}", set.zones.areas);
    }

    /// 体积收走一个聚类区域的**一部分**行时，剩下的成员重新决定这个区域的中心与半径。
    ///
    /// 这是对「仍被聚类区域拥有的行原样沿用 `zones.areas[old]`，只改 `rows`」的回归：
    /// 那样留下的区域中心落在已被收走的位置上，半径按原成员算，里面一个成员都不剩。
    /// 其余体积测试要么整片收走一个区域、要么一个都不收，旧实现全都能通过。
    #[test]
    fn a_partly_claimed_area_is_recomputed_from_its_leftovers() {
        // 21 行聚成 7 个区域；第一个区域是行 0..=3，中心 (2001.5, 2001.5)、半径 2.121。
        let (kinds, mut set) = clustered_courier(21, (2000.0, 2000.0));
        let kind = kinds.id_of("containers", "arc_courier").unwrap();
        let before = set.zones.areas[0];
        assert_eq!(before.rows, 4, "前提：区域 0 有四个成员");
        let members: Vec<usize> = (0..21).filter(|&i| set.zones.of_row[i] == Some(0)).collect();
        assert_eq!(members, [0, 1, 2, 3], "前提：区域 0 的成员是行 0..=3");

        // 体积中心 (2000, 2000)、半径 1.5：收走行 0（距离 0）与行 1（距离 1.414），
        // 行 2（距离 2.828）留在外面 —— 区域 0 只被收走一半。
        let cn = MarkerSet::from_cn(
            &cn_bytes_with(&kinds, &[], &[(8000, 8000, 6, kind as u32)]),
            "blue-gate",
            &kinds,
        )
        .unwrap();
        set.extend_cn(cn, &kinds);
        assert_eq!(set.rows.len(), 21, "没有新增离线行");
        assert_eq!(set.zones.areas.len(), 8, "一个体积区域 + 七个聚类区域（区域 0 仍剩两行）");

        let kept = set.zones.of_row[2].expect("行 2 仍属于某个区域");
        assert_eq!(set.zones.of_row[3], Some(kept), "行 2 与行 3 仍在同一个区域");
        assert_ne!(kept, 0, "留下的区域不是体积区域");
        let area = set.zones.areas[kept as usize];
        assert_eq!(area.rows, 2, "只剩两行");
        // 中心与半径取剩下两行的位置：(2002.5, 2002.5)，到 (2002, 2002) 与 (2003, 2003)
        // 各 0.707。沿用原值会得到中心 (2001.5, 2001.5)、半径 2.121。
        assert!(
            (area.centre.0 - 2002.5).abs() < 1e-6 && (area.centre.1 - 2002.5).abs() < 1e-6,
            "中心应是剩下两行的中点 {:?}",
            area.centre
        );
        assert!((area.radius - 0.5f64.hypot(0.5)).abs() < 1e-6, "半径 {} 应是 0.707", area.radius);
        // 剩下的每一行都真的落在自己区域的半径内 —— 这是沿用原值时会破的那条。
        for i in [2usize, 3] {
            let d = (set.rows[i].lat - area.centre.0).hypot(set.rows[i].lng - area.centre.1);
            assert!(d <= area.radius + 1e-9, "行 {i} 离中心 {d}，在半径 {} 之外", area.radius);
        }
    }

    /// 每个种类涉及哪些事件、各带多少点，按种类 id 索引。
    ///
    /// 大坝的事件位表：第 7 位夜间奇袭、第 9 位寒潮；第 18 位没有名字。
    #[test]
    fn each_kind_reports_the_events_it_is_involved_in_and_how_many_points() {
        let kinds = table();
        let text = r#"{"map":"dam","rows":[
          {"lat":0.0,"lng":0.0,"category":"containers","subcategory":"base_container","eventConditionMask":512},
          {"lat":10.0,"lng":0.0,"category":"containers","subcategory":"base_container","eventConditionMask":512},
          {"lat":20.0,"lng":0.0,"category":"containers","subcategory":"base_container","eventConditionMask":0},
          {"lat":30.0,"lng":0.0,"category":"containers","subcategory":"security_breach","eventConditionMask":512},
          {"lat":40.0,"lng":0.0,"category":"containers","subcategory":"security_breach","eventConditionMask":1},
          {"lat":60.0,"lng":0.0,"category":"events","subcategory":"snow_pile","eventConditionMask":128},
          {"lat":70.0,"lng":0.0,"zlayers":1,"category":"locations","subcategory":"extraction","eventConditionMask":512},
          {"lat":80.0,"lng":0.0,"zlayers":1,"category":"containers","subcategory":"security_breach","eventConditionMask":512}]}"#;
        let set = MarkerSet::from_json(text, &kinds).unwrap();
        let own = kind_events(&set, &kinds, 0);
        // 容器的两行都只在寒潮期间；掩码为 0 的那一行永远不画，不参与判定。
        // 它是事件专属的：没有任何一行常驻。
        assert_eq!(own[BASE_CONTAINER as usize].events(), [KindEvent { event: "Cold Snap", points: 2 }]);
        assert!(own[BASE_CONTAINER as usize].exclusive());
        // 保险柜有两行只在寒潮期间，另有一行常驻（掩码 1）：它涉及寒潮，但不是事件专属的。
        assert_eq!(own[3].events(), [KindEvent { event: "Cold Snap", points: 2 }]);
        assert!(!own[3].exclusive(), "保险柜有一行常驻");
        // 雪堆是 event_only 种类：它自己的掩码不参与判定，按寒潮的位算。
        assert_eq!(own[5].events(), [KindEvent { event: "Cold Snap", points: 1 }]);
        assert!(own[5].exclusive());
        // 撤离点只在第 0 层。
        assert_eq!(own[EXTRACTION as usize].events(), [KindEvent { event: "Cold Snap", points: 1 }]);
        assert!(kind_events(&set, &kinds, 1)[EXTRACTION as usize].events().is_empty());

        // 保险柜两行都只在寒潮期间时就是事件专属的，共 2 个点。
        let text = r#"{"map":"dam","rows":[
          {"lat":30.0,"lng":0.0,"category":"containers","subcategory":"security_breach","eventConditionMask":512},
          {"lat":80.0,"lng":0.0,"zlayers":1,"category":"containers","subcategory":"security_breach","eventConditionMask":512}]}"#;
        let set = MarkerSet::from_json(text, &kinds).unwrap();
        assert_eq!(kind_events(&set, &kinds, 0)[3].events(), [KindEvent { event: "Cold Snap", points: 2 }]);
        assert!(kind_events(&set, &kinds, 0)[3].exclusive());
        // 只看第 1 层时只剩一行，仍是事件专属的。
        assert_eq!(kind_events(&set, &kinds, 1)[3].events(), [KindEvent { event: "Cold Snap", points: 1 }]);
        assert!(kind_events(&set, &kinds, 1)[3].exclusive());

        // 没有任何行的种类没有归属。
        let empty = MarkerSet::from_json(r#"{"map":"dam","rows":[]}"#, &kinds).unwrap();
        assert!(kind_events(&empty, &kinds, 0).iter().all(|own| own.events().is_empty() && !own.exclusive()));
    }

    /// 同时带常驻位与事件位的行不算事件带来的：它任何时候都在，事件没有让它出现或消失。
    ///
    /// [`events::visible`] 见到第 0 位就放行，所以这样的行不会随事件隐藏；把它算成
    /// 「事件带来的点位」会让玩家在事件没进行时也去找它。
    #[test]
    fn a_row_that_is_always_there_and_also_in_an_event_is_not_brought_by_it() {
        let kinds = table();
        let text = r#"{"map":"dam","rows":[
          {"lat":0.0,"lng":0.0,"category":"containers","subcategory":"security_breach","eventConditionMask":513},
          {"lat":10.0,"lng":0.0,"category":"containers","subcategory":"security_breach","eventConditionMask":1}]}"#;
        let set = MarkerSet::from_json(text, &kinds).unwrap();
        let own = kind_events(&set, &kinds, 0);
        assert!(own[3].events().is_empty(), "{:?}", own[3].events());
        assert!(!own[3].exclusive(), "两行都常驻：没有任何一行是事件带来的");
        // 与画在地图上的口径一致：没有事件进行时这两行都在。
        let mut unknown = Vec::new();
        let picked = select(&set, &kinds, 0, &all(&kinds), &none(&kinds), &[], &mut unknown);
        assert_eq!(picked.rows.len(), 2);
        assert_eq!(picked.mode_total, 0, "寒潮进行与否都不改变这两行");
    }

    /// 一个种类可以同时涉及两个事件 —— 不论两个事件各占一行，还是一行同时指向两个事件；
    /// 本图事件表没有名字的位不算事件。
    #[test]
    fn a_kind_can_be_involved_in_two_events_and_unknown_bits_are_not_events() {
        let kinds = table();
        let text = r#"{"map":"dam","rows":[
          {"lat":0.0,"lng":0.0,"category":"containers","subcategory":"base_container","eventConditionMask":128},
          {"lat":10.0,"lng":0.0,"category":"containers","subcategory":"base_container","eventConditionMask":640},
          {"lat":20.0,"lng":0.0,"category":"containers","subcategory":"security_breach","eventConditionMask":262144}]}"#;
        let set = MarkerSet::from_json(text, &kinds).unwrap();
        let own = kind_events(&set, &kinds, 0);
        assert_eq!(
            own[BASE_CONTAINER as usize].events(),
            [
                KindEvent { event: "Night Raid", points: 2 },
                KindEvent { event: "Cold Snap", points: 1 },
            ],
            "按事件位表的顺序；640 的那一行在两个事件期间都出现，两个事件各记一次"
        );
        assert!(own[BASE_CONTAINER as usize].exclusive());
        // 保险柜只指向第 18 位：大坝事件表没有给它名字，而没有名字的位不会隐藏任何行，
        // 所以这一行实际上是常驻的。
        assert!(own[3].events().is_empty(), "{:?}", own[3].events());
        assert!(!own[3].exclusive());
    }

    /// 事件带来的点数按区域计：一个区域是一个物件，它的候选位置不是几个物件。
    #[test]
    fn event_points_count_an_area_once_however_many_candidate_positions_it_has() {
        let kinds = KindTable::builtin();
        let cache = kinds.id_of("containers", "raider_cache").expect("cache");
        // 一个刷新体积，中心 (2000, 2000)、半径 50 世界单位（量化值 ×0.25）。
        // 体积里有三个常驻候选位置与三个只在「暴露的奇袭者箱」（蓝门第 3 位）期间存在的
        // 候选位置：它们是同一个区域里的六个候选位置，不是六个物件。
        let mut rows = vec![
            (7960, 8000, u32::from(cache), 1, 1),
            (8000, 8000, u32::from(cache), 1, 1),
            (8040, 8000, u32::from(cache), 1, 1),
        ];
        for lat in [7960, 8000, 8040] {
            rows.push((lat, 8020, u32::from(cache), 1 << 3, 1));
        }
        let cn = MarkerSet::from_cn(&cn_bytes_with(&kinds, &rows, &[(8000, 8000, 200, u32::from(cache))]), "blue-gate", &kinds)
            .expect("cn rows parse");
        let mut set = MarkerSet::empty("blue-gate");
        set.extend_cn(cn, &kinds);
        assert_eq!(set.zones.areas.len(), 1, "前提：六行都落在这一个体积里");
        assert!(set.zones.of_row.iter().all(Option::is_some), "前提：每一行都是这个区域的候选位置");

        let own = kind_events(&set, &kinds, 0);
        // 这个区域里同种类已经有常驻行：它任何时候都在，三行事件候选位置没有带来新物件。
        assert!(own[usize::from(cache)].events().is_empty(), "{:?}", own[usize::from(cache)].events());
        assert!(!own[usize::from(cache)].exclusive());
    }

    /// 整个区域都只在事件期间存在时，它算一个物件；区域外的每一行各算一个。
    #[test]
    fn an_area_that_only_exists_during_an_event_counts_once() {
        let kinds = KindTable::builtin();
        let cache = kinds.id_of("containers", "raider_cache").expect("cache");
        // 两个体积：第一个里全是「暴露的奇袭者箱」（蓝门第 3 位）期间才有的候选位置，
        // 第二个里全是常驻的；另有一行在体积之外。
        let rows = vec![
            (7960, 8000, u32::from(cache), 1 << 3, 1),
            (8000, 8000, u32::from(cache), 1 << 3, 1),
            (8040, 8000, u32::from(cache), 1 << 3, 1),
            (8960, 8000, u32::from(cache), 1, 1),
            (9000, 8000, u32::from(cache), 1, 1),
            (40000, 40000, u32::from(cache), 1 << 3, 1),
        ];
        let volumes = [(8000, 8000, 200, u32::from(cache)), (9000, 8000, 200, u32::from(cache))];
        let cn = MarkerSet::from_cn(&cn_bytes_with(&kinds, &rows, &volumes), "blue-gate", &kinds).expect("cn rows parse");
        let mut set = MarkerSet::empty("blue-gate");
        set.extend_cn(cn, &kinds);
        assert_eq!(set.zones.areas.len(), 2, "前提：两个体积各收下自己的行");
        assert_eq!(set.zones.of_row[5], None, "前提：最后一行在体积之外");

        let own = kind_events(&set, &kinds, 0);
        // 第一个区域里的三行是一个物件，体积外的那一行是另一个：共 2 个。
        assert_eq!(own[usize::from(cache)].events(), [KindEvent { event: "Uncovered Caches", points: 2 }]);
        assert!(!own[usize::from(cache)].exclusive(), "第二个区域常驻");
    }

    /// 落在已有常驻行的区域里的事件限定行不算：那个区域任何时候都在，事件没有带来新物件。
    ///
    /// 实测（裂潮镇背包）：一行只在夜间奇袭期间存在，落在同一个背包区域里，而那个区域另有
    /// 12 行常驻 —— 画在地图上的背包数在事件前后都是 1。按行数算会说成「夜间奇袭 +1」。
    #[test]
    fn an_event_row_inside_an_area_that_is_always_there_brings_nothing() {
        let kinds = KindTable::builtin();
        let bag = kinds.id_of("containers", "bag").expect("bag");
        let rows = vec![
            (7960, 8000, u32::from(bag), 1, 1),
            (8000, 8000, u32::from(bag), 1, 1),
            (8040, 8000, u32::from(bag), 1 << 7, 1),
        ];
        let cn = MarkerSet::from_cn(&cn_bytes_with(&kinds, &rows, &[(8000, 8000, 200, u32::from(bag))]), "riven-tides", &kinds)
            .expect("cn rows parse");
        let mut set = MarkerSet::empty("riven-tides");
        set.extend_cn(cn, &kinds);
        assert!(set.zones.of_row.iter().all(Option::is_some), "前提：三行都在同一个体积里");

        let own = kind_events(&set, &kinds, 0);
        assert!(own[usize::from(bag)].events().is_empty(), "{:?}", own[usize::from(bag)].events());
        assert!(!own[usize::from(bag)].exclusive());
        // 画在地图上的口径：夜间奇袭进行与否，背包都是 1 个（行数 2 → 3，物件数不变）。
        let objects = |bits: &[u8]| {
            let mut unknown = Vec::new();
            let picked = select(&set, &kinds, 0, &vec![true; kinds.len()], &vec![false; kinds.len()], bits, &mut unknown);
            let mut areas: Vec<u32> = Vec::new();
            let mut loose = 0usize;
            for &i in &picked.rows {
                match set.zones.of_row[i as usize] {
                    Some(area) if !areas.contains(&area) => areas.push(area),
                    Some(_) => {}
                    None => loose += 1,
                }
            }
            areas.len() + loose
        };
        assert_eq!(objects(&[]), 1);
        assert_eq!(objects(&[7]), 1, "事件没有让这个区域多出来");
    }

    /// 体积只收同种类的行：不同种类的行不会被吸进别人的区域里。
    #[test]
    fn cn_volumes_only_take_their_own_kind() {
        let kinds = KindTable::from_json(KINDS).unwrap();
        let mut set = MarkerSet::from_json(r#"{"map":"dam","rows":[]}"#, &kinds).unwrap();
        // 种类 0 的体积，种类 1 的行落在它的范围内。
        let cn = MarkerSet::from_cn(
            &cn_bytes_with(&kinds, &[(8000, 8000, 1, 1, u32::MAX)], &[(8000, 8000, 200, 0)]),
            "dam",
            &kinds,
        )
        .unwrap();
        set.extend_cn(cn, &kinds);
        // 种类 1 不是区域种类，所以它不属于任何区域；种类 0 的体积没收到任何行，不进表。
        assert!(set.zones.of_row[0].is_none(), "别种类的行不该被吸进这个体积");
        assert!(set.zones.areas.is_empty(), "没收行的体积不建区域");
    }

    /// 区域的 `rows` 与实际成员数一致。
    #[test]
    fn zone_member_counts_match_their_rows() {
        let (kinds, mut set) = clustered_courier(21, (2000.0, 2000.0));
        let kind = kinds.id_of("containers", "arc_courier").unwrap();
        let cn = MarkerSet::from_cn(
            &cn_bytes_with(
                &kinds,
                &[(8000, 8000, kind as u32, 1, u32::MAX), (8040, 8000, kind as u32, 1, u32::MAX)],
                &[(8000, 8000, 200, kind as u32)],
            ),
            "blue-gate",
            &kinds,
        )
        .unwrap();
        set.extend_cn(cn, &kinds);
        let mut counted = vec![0u32; set.zones.areas.len()];
        for id in set.zones.of_row.iter().flatten() {
            counted[*id as usize] += 1;
        }
        for (i, area) in set.zones.areas.iter().enumerate() {
            assert_eq!(area.rows, counted[i], "区域 {i} 的 rows 与成员数不符");
        }
    }
}
