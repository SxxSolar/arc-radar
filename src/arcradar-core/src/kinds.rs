//! 标记种类：每一行标记都要对照解析的 `(category, subcategory)` 表。
//!
//! 一个种类由这一对标识，绝不只由子类别标识：`antenna` 同时存在于 `events` 与
//! `locations` 下，那是两个不同的种类，优先级也不同。种类 id 是该行在表里的下标，
//! 所以只有表不变时 id 才稳定：
//! 任何东西都不允许跨数据包更新按 id 持久化。
//!
//! 内置表是 `docs/KINDS.md`。数据包里的 `kinds.json` 带着同样的行，所以数据包可以
//! 改名或改色而不需要新构建；`to_json` 把这种形状写回去。

use serde::{Deserialize, Serialize};

/// v1 范围内的类别。任务（`quests`）与 ARC 刷新（`arc`）标记不在范围内，加载标记时
/// 它们的行会被丢弃。
const IN_SCOPE: [&str; 4] = ["containers", "locations", "nature", "events"];

/// 一种标记。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kind {
    pub category: String,
    pub subcategory: String,
    /// 显示名。
    pub zh: String,
    /// 绘制优先级：数字越小越赢得屏幕单元。
    pub priority: u8,
    /// 用户不动配置时该种类是否显示。
    pub default_on: bool,
    /// 标记颜色，`0xRRGGBB`。
    pub color: [u8; 3],
}

/// 种类表；一个种类的 id 就是它的下标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KindTable {
    kinds: Vec<Kind>,
}

/// `kinds.json` 的一行。
#[derive(Serialize, Deserialize)]
struct KindRow {
    category: String,
    subcategory: String,
    zh: String,
    priority: u8,
    #[serde(rename = "default")]
    default_on: bool,
    color: String,
}

/// `(category, subcategory, 中文名, 优先级, 默认, 颜色)` —— `docs/KINDS.md` 的四张表。
const BUILTIN: [(&str, &str, &str, u8, bool, [u8; 3]); 83] = [
    // containers（容器）
    ("containers", "security_breach", "保险柜", 2, true, hex_color("#ff7ad9")),
    ("containers", "weapon_case", "武器箱", 3, true, hex_color("#ffd23f")),
    ("containers", "combat_supplies", "战斗补给", 4, true, hex_color("#c0a0ff")),
    ("containers", "utility_crate", "手雷筒", 4, true, hex_color("#ff9f43")),
    ("containers", "med_crate", "医疗箱", 4, true, hex_color("#4dd2ff")),
    ("containers", "ammo_crate", "弹药箱", 5, true, hex_color("#ffa94d")),
    ("containers", "raider_cache", "奇袭者箱", 6, true, hex_color("#f1f3f5")),
    ("containers", "frozen_raider_cache", "冰封的奇袭者箱", 6, true, hex_color("#bfe9ff")),
    ("containers", "hurricane_cache", "飓风物资箱", 6, false, hex_color("#9ad0ff")),
    ("containers", "breachable_container", "可破坏容器", 8, false, hex_color("#b197fc")),
    ("containers", "android", "仿生机器人", 8, false, hex_color("#b8c0ff")),
    ("containers", "arc_courier", "ARC 信使", 8, false, hex_color("#7fd1c7")),
    ("containers", "arc_probe", "ARC 探测器", 8, false, hex_color("#7fb2ff")),
    ("containers", "arc_husk", "ARC 残骸", 8, false, hex_color("#9fb3c8")),
    ("containers", "baron_husk", "“男爵”残骸", 8, false, hex_color("#d0a3c8")),
    ("containers", "deforester_husk", "“伐木者”残骸", 8, false, hex_color("#a8c9a3")),
    ("containers", "rocketeer_husk", "“火箭手”残骸", 8, false, hex_color("#ffb07a")),
    ("containers", "wasp_husk", "“黄蜂”残骸", 8, false, hex_color("#e8d44d")),
    ("containers", "locker", "储物柜", 9, false, hex_color("#ced4da")),
    ("containers", "computer", "电脑", 9, false, hex_color("#74c0fc")),
    ("containers", "car", "车辆后备箱", 9, false, hex_color("#adb5bd")),
    ("containers", "suitcase", "手提箱", 9, false, hex_color("#dee2e6")),
    ("containers", "bag", "背包", 9, false, hex_color("#dee2e6")),
    ("containers", "basket", "果篮", 9, false, hex_color("#ffd8a8")),
    ("containers", "kitchen_cabinet", "厨房橱柜", 9, false, hex_color("#e9ecef")),
    ("containers", "drawers_cabinets", "抽屉柜", 9, false, hex_color("#adb5bd")),
    ("containers", "box", "箱子", 9, false, hex_color("#c9b38f")),
    ("containers", "electrical_container", "电气柜", 9, false, hex_color("#f2d16b")),
    ("containers", "industrial_container", "工业集装箱", 9, false, hex_color("#b0b7bf")),
    ("containers", "base_container", "容器", 10, false, hex_color("#868e96")),
    // locations（地点）
    ("locations", "extraction", "撤离点", 0, true, hex_color("#35e06a")),
    ("locations", "hatch", "奇袭者暗门", 0, true, hex_color("#35e06a")),
    ("locations", "mast_lift", "升降机", 0, true, hex_color("#4cc9f0")),
    ("locations", "locked_room", "上锁的房间", 1, true, hex_color("#ff4d4d")),
    ("locations", "supply_station", "补给呼叫站", 7, true, hex_color("#7cffb2")),
    ("locations", "field_depot", "前线仓库", 7, true, hex_color("#ffbc13")),
    ("locations", "field_crate", "前线仓库箱子", 8, false, hex_color("#d9a441")),
    ("locations", "fuel-cell", "能量电池", 8, true, hex_color("#ffe066")),
    ("locations", "breach_room", "破拆房间", 8, false, hex_color("#ff8787")),
    ("locations", "button", "按钮", 8, false, hex_color("#ffa8a8")),
    ("locations", "emergency_shelter", "应急避难所", 8, false, hex_color("#63e6be")),
    ("locations", "mountaineers_detector", "登山者探测器", 8, false, hex_color("#ffe8cc")),
    ("locations", "zipline", "滑索", 9, false, hex_color("#66d9e8")),
    ("locations", "player_spawn", "出生点", 9, false, hex_color("#495057")),
    ("locations", "metro_entrance", "地铁入口", 9, false, hex_color("#99e9f2")),
    ("locations", "metro_station", "地铁站", 9, false, hex_color("#7cc4f5")),
    ("locations", "gondola_landing", "缆车落点", 9, false, hex_color("#91a7ff")),
    ("locations", "raider_camp", "奇袭者营地", 9, false, hex_color("#9aa5b1")),
    ("locations", "antenna", "天线", 9, false, hex_color("#ffc078")),
    // nature（自然物）
    ("nature", "great-mullein", "大毛蕊花", 10, false, hex_color("#ffe066")),
    ("nature", "agave", "龙舌兰", 10, false, hex_color("#8ce99a")),
    ("nature", "apricot", "杏子", 10, false, hex_color("#ffc078")),
    ("nature", "candleberries", "烛莓", 10, false, hex_color("#ff8787")),
    ("nature", "fertilizer", "肥料", 10, false, hex_color("#a68a64")),
    ("nature", "moss", "苔藓", 10, false, hex_color("#94d82d")),
    ("nature", "mushroom", "蘑菇", 10, false, hex_color("#e599f7")),
    ("nature", "prickly-pear", "仙人果", 10, false, hex_color("#69db7c")),
    ("nature", "roots", "根茎", 10, false, hex_color("#c9a26b")),
    ("nature", "lemons", "柠檬", 10, false, hex_color("#fff3bf")),
    ("nature", "olive", "橄榄", 10, false, hex_color("#a9e34b")),
    // events（活动物件）
    ("events", "locked_gate_key", "上锁大门钥匙", 6, false, hex_color("#ff5c8a")),
    ("events", "bunker", "地堡", 8, false, hex_color("#d9c27a")),
    ("events", "assessor", "评估者", 10, false, hex_color("#ffa94d")),
    ("events", "dig_spot", "挖掘点", 10, false, hex_color("#fcc419")),
    ("events", "frigate_cargo", "护卫舰货物", 10, false, hex_color("#74c0fc")),
    ("events", "security_camera", "监控摄像头", 10, false, hex_color("#fa5252")),
    ("events", "ship_model", "船模", 10, false, hex_color("#4dabf7")),
    ("events", "snow_pile", "雪堆", 10, false, hex_color("#e7f5ff")),
    ("events", "harvester", "收割者", 10, false, hex_color("#ff9f59")),
    ("events", "mine", "地雷", 10, false, hex_color("#f06595")),
    ("events", "antenna", "天线", 10, false, hex_color("#ffb86b")),
    ("events", "bird", "鸟巢", 10, false, hex_color("#9be7c4")),
    ("events", "calibrated_transmitter", "校准发射器", 10, false, hex_color("#6ee7b7")),
    ("events", "car_alarm", "车辆警报", 10, false, hex_color("#ff6b6b")),
    ("events", "carrier_hatch", "航母舱门", 10, false, hex_color("#8cc8ff")),
    ("events", "drop_in_loot", "空投战利品", 10, false, hex_color("#ffd43b")),
    ("events", "emperor_payload", "“皇帝”载荷", 10, false, hex_color("#d98cf0")),
    ("events", "flash_freeze", "急冻", 10, false, hex_color("#a5d8ff")),
    ("events", "piano", "钢琴", 10, false, hex_color("#d0bfff")),
    ("events", "puzzle_button", "谜题按钮", 10, false, hex_color("#ffc9c9")),
    ("events", "snow_dig_spot", "雪中挖掘点", 10, false, hex_color("#d0ebff")),
    ("events", "snowblind_dig_spot", "雪盲挖掘点", 10, false, hex_color("#c5f6fa")),
    ("events", "snowblind_snow_pile", "雪盲雪堆", 10, false, hex_color("#e3fafc")),
];

/// `#rrggbb` → `[r, g, b]`，在编译期完成，这样 [`BUILTIN`] 里写错的字面量会让构建失败，
/// 而不是变成一个黑色标记。
const fn hex_color(text: &str) -> [u8; 3] {
    let b = text.as_bytes();
    assert!(b.len() == 7 && b[0] == b'#', "colour literal is not #rrggbb");
    let mut out = [0u8; 3];
    let mut i = 0;
    while i < 3 {
        out[i] = hex_nibble(b[1 + 2 * i]) * 16 + hex_nibble(b[2 + 2 * i]);
        i += 1;
    }
    out
}

const fn hex_nibble(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => panic!("colour literal is not #rrggbb"),
    }
}

/// `#rrggbb` → `[r, g, b]`。
fn parse_color(text: &str) -> Result<[u8; 3], String> {
    let hex = text
        .strip_prefix('#')
        .filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("颜色 {text:?} 不是 #rrggbb"))?;
    let channel = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|e| e.to_string());
    Ok([channel(0)?, channel(2)?, channel(4)?])
}

/// `[r, g, b]` → `#rrggbb`。
fn format_color(color: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", color[0], color[1], color[2])
}

fn kind_from_row(row: KindRow) -> Result<Kind, String> {
    Ok(Kind {
        color: parse_color(&row.color)?,
        category: row.category,
        subcategory: row.subcategory,
        zh: row.zh,
        priority: row.priority,
        default_on: row.default_on,
    })
}

impl KindTable {
    /// `docs/KINDS.md` 里的 83 个范围内种类，按 `(category, subcategory)` 排序。
    ///
    /// 这个顺序就是种类 id 的顺序，`tools/pack.py` 也按同样的顺序写 `kinds.json`，
    /// 所以数据包的 id 等于内置 id。
    pub fn builtin() -> Self {
        let mut kinds: Vec<Kind> = BUILTIN
            .iter()
            .map(|&(category, subcategory, zh, priority, default_on, color)| Kind {
                category: category.to_string(),
                subcategory: subcategory.to_string(),
                zh: zh.to_string(),
                priority,
                default_on,
                color,
            })
            .collect();
        kinds.sort_by(|a, b| (&a.category, &a.subcategory).cmp(&(&b.category, &b.subcategory)));
        Self { kinds }
    }

    /// 解析数据包的 `kinds.json`。每一行都保留，包括范围外的：数据包可能带着比内置表
    /// 更多的行，
    /// 画哪些行是调用方的事。
    pub fn from_json(text: &str) -> Result<Self, String> {
        let rows: Vec<KindRow> =
            serde_json::from_str(text).map_err(|e| format!("kinds.json 解析失败: {e}"))?;
        let mut kinds = Vec::with_capacity(rows.len());
        for row in rows {
            kinds.push(kind_from_row(row)?);
        }
        Ok(Self { kinds })
    }

    /// 本表的 `kinds.json` 文本，按表序。
    ///
    /// 顺序就是 id，所以由这段文本解析出的表 id 相同 —— 对任何表，往返都是恒等的。
    /// 内置表按 `(category, subcategory)` 排序，
    /// 所以它产生的文本也是有序的。
    pub fn to_json(&self) -> String {
        let rows: Vec<KindRow> = self
            .kinds
            .iter()
            .map(|k| KindRow {
                category: k.category.clone(),
                subcategory: k.subcategory.clone(),
                zh: k.zh.clone(),
                priority: k.priority,
                default_on: k.default_on,
                color: format_color(k.color),
            })
            .collect();
        // 字符串、数字与布尔值：这里没有 `serde_json` 会拒绝的东西。
        serde_json::to_string_pretty(&rows).expect("kind rows are plain data")
    }

    pub fn len(&self) -> usize {
        self.kinds.len()
    }

    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    pub fn get(&self, id: u16) -> Option<&Kind> {
        self.kinds.get(usize::from(id))
    }

    /// 具有这对 `(category, subcategory)` 的种类的 id。
    pub fn id_of(&self, category: &str, subcategory: &str) -> Option<u16> {
        self.kinds
            .iter()
            .position(|k| k.category == category && k.subcategory == subcategory)
            .and_then(|i| u16::try_from(i).ok())
    }

    /// 每个种类的默认开关，按种类 id 索引。
    pub fn defaults(&self) -> Vec<bool> {
        self.kinds.iter().map(|k| k.default_on).collect()
    }

    /// 一个类别是否在 v1 范围内。
    pub fn in_scope(category: &str) -> bool {
        IN_SCOPE.contains(&category)
    }

    /// 本表种类 id 的指纹：按表序的 `(category, subcategory)` 序列的 FNV-1a 32 位哈希。
    ///
    /// 种类 id 就是下标，所以只有这个序列决定 id 的含义；中文名、优先级、默认开关与
    /// 颜色都不参与 —— 改它们不会让已写出的文件失效。`tools/cn_format.py` 用同样的算法把
    /// 指纹写进 `.cn` 的文件头，程序读入时比对：种类表增删或换序之后，旧的 `.cn` 会
    /// 静默指向错误的种类，那必须报错而不是画错。
    pub fn id_fingerprint(&self) -> u32 {
        let mut h: u32 = 0x811C_9DC5;
        for k in &self.kinds {
            let bytes = k
                .category
                .bytes()
                .chain(std::iter::once(0u8))
                .chain(k.subcategory.bytes())
                .chain(std::iter::once(0u8));
            for b in bytes {
                h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
            }
        }
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `docs/KINDS.md` 的四张表，按 `tools/pack.py` 的解析方式解析：
    /// 每行 `(category, subcategory, 中文名, 优先级, 默认, 颜色)`。
    fn doc_rows() -> Vec<(String, String, String, u8, bool, String)> {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/KINDS.md");
        let doc = std::fs::read_to_string(path).expect("docs/KINDS.md");
        let mut rows = Vec::new();
        let mut category: Option<String> = None;
        for line in doc.lines() {
            if let Some(title) = line.strip_prefix("## ") {
                // "containers（容器）" -> "containers"；其它小节没有范围内的种类。
                let name = title.split('（').next().unwrap_or("").trim();
                category = IN_SCOPE.contains(&name).then(|| name.to_string());
                continue;
            }
            if !line.starts_with("| `") {
                continue;
            }
            let Some(category) = &category else { continue };
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            let priority: u8 = cells[3].parse().expect("priority");
            let default_on = match cells[4] {
                "开" => true,
                "关" => false,
                other => panic!("unexpected default {other}"),
            };
            rows.push((
                category.clone(),
                cells[1].trim_matches('`').to_string(),
                cells[2].to_string(),
                priority,
                default_on,
                cells[5].to_string(),
            ));
        }
        rows
    }

    #[test]
    fn the_builtin_table_is_the_documented_one() {
        let table = KindTable::builtin();
        let doc = doc_rows();
        assert_eq!(doc.len(), 83);
        assert_eq!(table.len(), 83);
        assert_eq!(table.defaults().iter().filter(|on| **on).count(), 15);
        for (category, subcategory, zh, priority, default_on, color) in doc {
            let id = table
                .id_of(&category, &subcategory)
                .unwrap_or_else(|| panic!("missing kind {category}/{subcategory}"));
            let kind = table.get(id).expect("kind");
            assert_eq!(kind.zh, zh, "{category}/{subcategory}");
            assert_eq!(kind.priority, priority, "{category}/{subcategory}");
            assert_eq!(kind.default_on, default_on, "{category}/{subcategory}");
            assert_eq!(format_color(kind.color), color, "{category}/{subcategory}");
        }
        for kind in &table.kinds {
            assert!(KindTable::in_scope(&kind.category));
        }
    }

    #[test]
    fn ids_are_unique_and_within_u16() {
        let table = KindTable::builtin();
        for (i, kind) in table.kinds.iter().enumerate() {
            assert_eq!(table.id_of(&kind.category, &kind.subcategory), Some(i as u16));
            assert!(table.get(i as u16).is_some());
        }
        assert!(table.get(table.len() as u16).is_none());
        assert!(!table.is_empty());
    }

    #[test]
    fn antenna_is_two_kinds() {
        let table = KindTable::builtin();
        let events = table.id_of("events", "antenna").expect("events/antenna");
        let locations = table.id_of("locations", "antenna").expect("locations/antenna");
        assert_ne!(events, locations);
        assert_eq!(table.get(events).expect("kind").priority, 10);
        assert_eq!(table.get(locations).expect("kind").priority, 9);
        assert!(table.id_of("nature", "antenna").is_none());
    }

    #[test]
    fn task_and_arc_categories_are_out_of_scope() {
        assert!(!KindTable::in_scope("quests"));
        assert!(!KindTable::in_scope("arc"));
        assert!(!KindTable::in_scope(""));
        for category in IN_SCOPE {
            assert!(KindTable::in_scope(category));
        }
        let table = KindTable::builtin();
        assert!(table.id_of("quests", "anything").is_none());
        assert!(table.id_of("arc", "anything").is_none());
    }

    #[test]
    fn json_round_trips() {
        let table = KindTable::builtin();
        let text = table.to_json();
        let back = KindTable::from_json(&text).expect("parse");
        assert_eq!(back, table);
        // id 经得起往返，标记就是对照它解析的。
        assert_eq!(
            back.id_of("containers", "security_breach"),
            table.id_of("containers", "security_breach")
        );
        let back2 = KindTable::from_json(&back.to_json()).expect("parse");
        assert_eq!(back2, back);
    }

    #[test]
    fn json_is_sorted_by_category_then_subcategory() {
        let table = KindTable::builtin();
        let text = table.to_json();
        let parsed: serde_json::Value = serde_json::from_str(&text).expect("json");
        let rows = parsed.as_array().expect("array");
        assert_eq!(rows.len(), 83);
        let keys: Vec<(String, String)> = rows
            .iter()
            .map(|r| {
                (
                    r["category"].as_str().unwrap_or_default().to_string(),
                    r["subcategory"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
        assert_eq!(rows[0]["category"], "containers");
        assert_eq!(rows[0]["subcategory"], "ammo_crate");
        assert_eq!(rows[0]["color"], "#ffa94d");
        assert_eq!(rows[0]["default"], true);
        assert_eq!(rows[0]["priority"], 5);
    }

    #[test]
    fn malformed_json_is_an_error() {
        assert!(KindTable::from_json("[]").expect("empty").is_empty());
        assert!(KindTable::from_json("not json").is_err());
        assert!(KindTable::from_json(r#"[{"category": "containers"}]"#).is_err());
        assert!(
            KindTable::from_json(
                r#"[{"category":"nature","subcategory":"moss","zh":"苔藓","priority":10,"default":false,"color":"green"}]"#
            )
            .is_err()
        );
    }

    /// 指纹与 `tools/cn_format.py` 的 `id_fingerprint` 逐字节相同。
    ///
    /// 这个值由 Python 侧对 `data/kinds.json`（83 种）算出：两边任何一处改了算法，
    /// 已打包的 `.cn` 都会被判为「按另一张种类表写的」而全部拒绝。
    #[test]
    fn the_fingerprint_matches_the_packers() {
        assert_eq!(KindTable::builtin().id_fingerprint(), 0x12ef_18d5);
    }

    /// 指纹只覆盖 `(category, subcategory)` 序列：改名、改色、改优先级都不改它，
    /// 换序或增删才改。
    #[test]
    fn the_fingerprint_covers_only_the_id_sequence() {
        let table = KindTable::builtin();
        let text = table.to_json();
        let renamed = text
            .replacen("\"zh\": \"弹药箱\"", "\"zh\": \"改过的名字\"", 1)
            .replacen("\"priority\": 5", "\"priority\": 9", 1);
        assert_ne!(renamed, text, "测试前提：内置表里确实有这两个值");
        assert_eq!(
            KindTable::from_json(&renamed).expect("parse").id_fingerprint(),
            table.id_fingerprint()
        );

        // 换序会改指纹。
        let rows: Vec<serde_json::Value> = serde_json::from_str(&text).expect("json");
        let mut swapped = rows.clone();
        swapped.swap(0, 1);
        let swapped = serde_json::to_string(&swapped).expect("json");
        assert_ne!(
            KindTable::from_json(&swapped).expect("parse").id_fingerprint(),
            table.id_fingerprint()
        );
    }

    #[test]
    fn colours_parse() {
        assert_eq!(parse_color("#ff7ad9"), Ok([0xff, 0x7a, 0xd9]));
        assert_eq!(parse_color("#000000"), Ok([0, 0, 0]));
        assert!(parse_color("ff7ad9").is_err());
        assert!(parse_color("#ff7ad").is_err());
        assert!(parse_color("#gg7ad9").is_err());
        // 内置表走的就是这个编译期解析器。
        assert_eq!(hex_color("#ff7ad9"), [0xff, 0x7a, 0xd9]);
        assert_eq!(hex_color("#000000"), [0, 0, 0]);
        assert_eq!(hex_color("#FF7AD9"), [0xff, 0x7a, 0xd9]);
    }
}
