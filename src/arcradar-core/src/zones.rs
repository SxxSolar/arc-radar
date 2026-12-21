//! 刷新区域：把点位数据里的候选位置归并成它们所属的区域。
//!
//! 有些种类不是单个对象。点位数据列出了游戏在刷新区域内可能选取的每一个位置，
//! 于是一个区域会在几十米内（世界单位，1 单位约 0.09–0.47 米）显示成几十个标记，玩家
//! 分不清哪些是一个区域。
//! 本模块把这类种类归并成每个区域一个标记，画在区域中心，
//! 这才是玩家能据以行动的东西。
//!
//! 哪些种类是区域、一张地图有多少个区域，是关于游戏的事实，而不是关于数据的事实。
//! [`AREAS`] 里的每个数字都是 AllThings.how 标记数据库给出的普通回合刷新点数
//! （<https://allthings.how/arc-raiders/map/raider-cache/>、`…/crashed-arc-probe/`、
//! `…/arc-courier/`、`…/buried-mine/`），挖掘点除外，它来自 ARC Raider Tools 的 2.6
//! 页面（<https://raider-tools.app/updates/2.6/>）。
//! 其中三个数字是按地图条件而不是普通回合给出的 —— 航天港的 32 个突袭者缓存、
//! 21 个探测器、16 个信使列在 Hidden Bunker 之下 —— 而它们对应的行完全不带
//! 事件掩码；两种情况下行都照样被划分。
//!
//! 只有当行确实是一团候选位置时才使用数字：每个区域至少 [`MIN_ROWS_PER_AREA`] 行。
//! Riven Tides 有 31 行探测器对应 13 个公布的点位、14 行信使对应 12 个，Pendola Pass 有
//! 14 行突袭者缓存对应 22 个：在这些地方合并会凭猜测藏掉真实的地点，
//! 所以这些行保持原样。
//!
//! 某个种类里不属于普通回合区域的行 —— 事件的行，以及另一图层的行 —— 在它们位于
//! 某个区域半径 [`REACH`] 倍范围内时，并入自己图层上同种类（或 [`HOSTS`] 中其宿主种类）
//! 最近的区域：
//! 它们是同一地点的更多位置。
//! 不靠近任何区域的行仍是一个独立的标记。
//!
//! # 为什么不再画范围圈
//!
//! 区域只用来把候选位置归并成中心一个标记；它的半径**不再画成圈**，因为没有一个来源能说
//! 「这就是刷新范围」：
//!
//! - 关卡里 `ActorSpawnerComponent.PlacementPointList` 的点云包络（大坝实测 2.8–102.9 米，
//!   差 37 倍；屏幕上 20–728 px，而徽标半径只有 16 px）。
//! - 本模块的 Ward 聚类包络：形状由 [`AREAS`] 里公布的区域数决定，与关卡实际摆放无关。
//! - 关卡里 `ActorSpawner.Volumes` 的圆柱 `HalfBounds`：实测是 spawner 的作用范围，不是
//!   候选位置集合（圈内的同类公开点只有 0–2 个，而点云一个区域有 3+ 个候选）。
//! 这几者互相矛盾，画上去只是把不确定伪装成精确。候选位置数写在提示框里
//! （「N 个候选位置」）。
//!
//! 点位数据：随数据包分发的国服点位。

use std::collections::{BTreeMap, BTreeSet};

use crate::kinds::KindTable;
use crate::markers::{MarkerSet, Row};

/// 一张地图上一个种类在普通回合里的刷新区域数，
/// 按上述来源给出。
///
/// 该表以 `(map, subcategory)` 为键，只收录行是候选位置的种类；其余种类一律不处理。
/// 只有行是候选位置的种类；其余种类一律不处理。
const AREAS: &[(&str, &str, u32)] = &[
    ("dam", "raider_cache", 47),
    ("blue-gate", "raider_cache", 24),
    ("riven-tides", "raider_cache", 18),
    ("buried-city", "raider_cache", 16),
    ("pendola-pass", "raider_cache", 22),
    ("spaceport", "raider_cache", 32),
    ("dam", "arc_probe", 18),
    ("blue-gate", "arc_probe", 14),
    ("buried-city", "arc_probe", 10),
    ("spaceport", "arc_probe", 21),
    ("dam", "arc_courier", 17),
    ("pendola-pass", "arc_courier", 12),
    ("buried-city", "arc_courier", 9),
    ("blue-gate", "arc_courier", 7),
    ("spaceport", "arc_courier", 16),
    ("blue-gate", "mine", 18),
    ("buried-city", "dig_spot", 23),
    ("spaceport", "dig_spot", 17),
    ("blue-gate", "dig_spot", 20),
    ("dam", "dig_spot", 12),
    ("riven-tides", "dig_spot", 19),
];

/// `(map, subcategory, 宿主 category, 宿主 subcategory)`：在另一种类的区域里刷新的种类。
/// First Wave 缓存出现在突袭者缓存的位置
/// （<https://arcraidershub.com/guides/first-wave-caches-guide>），在同时有这两种的每张
/// 地图上，它们的行都落在突袭者缓存区域之内。
const HOSTS: &[(&str, &str, &str, &str)] = &[
    ("dam", "hurricane_cache", "containers", "raider_cache"),
    ("blue-gate", "hurricane_cache", "containers", "raider_cache"),
    ("buried-city", "hurricane_cache", "containers", "raider_cache"),
    ("spaceport", "hurricane_cache", "containers", "raider_cache"),
];

/// 把这些行当作一团候选位置所需的、每个公布区域的最少行数。
const MIN_ROWS_PER_AREA: usize = 3;

/// 区域中心向外多远仍把一行算进来，以其半径的倍数计。
const REACH: f64 = 1.5;

/// 表示「所有图层」的图层掩码，`2^31 - 1`。完全没有命名图层的行（[`u32::MAX`]）
/// 同样在所有图层上。
const ALL_LAYERS: u32 = i32::MAX as u32;

/// `(map, subcategory)` 的公布区域数，如果该种类在这张图上属于区域种类。
pub fn areas_of(map: &str, subcategory: &str) -> Option<u32> {
    AREAS.iter().find(|(m, s, _)| *m == map && *s == subcategory).map(|&(_, _, k)| k)
}

/// 一个刷新区域：它在哪、覆盖多远、含多少个候选位置。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zone {
    /// 区域中心的世界坐标 `(lat, lng)`。
    pub centre: (f64, f64),
    /// 以中心为基准、容纳该区域各行的半径，世界单位。
    pub radius: f64,
    /// 该区域包含的行数。
    pub rows: u32,
}

/// 一个标记集合的全部区域，以及哪些行是哪个区域的候选位置。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Zones {
    /// 对集合的每一行，它是哪个区域的候选位置。
    pub of_row: Vec<Option<u32>>,
    pub areas: Vec<Zone>,
}

impl Zones {
    /// 行 `row` 是哪个区域的候选位置，如果是的话。
    pub fn area(&self, row: u32) -> Option<&Zone> {
        self.areas.get(*self.of_row.get(row as usize)?.as_ref()? as usize)
    }
}

/// 一个集合里所有区域种类的区域。
pub fn zones(set: &MarkerSet, kinds: &KindTable) -> Zones {
    build(set, kinds, AREAS, HOSTS)
}

/// 一种种类的哪些行被划在一起：种类、它们需要的事件（第 0 位「无事件」不算）以及它们
/// 所在的图层。
type Group = (u16, u64, u32);

fn build(set: &MarkerSet, kinds: &KindTable, table: &[(&str, &str, u32)], hosts: &[(&str, &str, &str, &str)]) -> Zones {
    let mut out = Zones { of_row: vec![None; set.rows.len()], areas: Vec::new() };
    // 本集合各行命名的图层。没有图层掩码的行在所有图层上，而点位数据既用 `2^31 - 1`
    // 表示「所有图层」，也同样经常直接省掉这个字段：在只有一层的地图上，两种写法都
    // 与命名那一层的行并列出现，所以只有哨兵值以下的各位才说明到底有哪些图层。
    // 以下各位才说明到底有哪些图层。
    let layers = set
        .rows
        .iter()
        .filter(|r| r.layers != u32::MAX)
        .fold(0u32, |m, r| m | (r.layers & ALL_LAYERS));
    let layers_of = |row: &Row| if row.layers == u32::MAX { layers } else { row.layers & layers };
    let mut groups: BTreeMap<Group, Vec<u32>> = BTreeMap::new();
    for (i, row) in set.rows.iter().enumerate() {
        if kinds.get(row.kind).is_none() {
            continue;
        }
        groups
            .entry((row.kind, row.mask.unwrap_or(0) & !1, layers_of(row)))
            .or_default()
            .push(i as u32);
    }

    // 普通回合的区域：区域种类里始终存在、位于同一组图层上的行，
    // 按公布的区域数划分。
    let mut members: Vec<Vec<u32>> = Vec::new();
    let mut by_kind: BTreeMap<(u16, u32), Vec<u32>> = BTreeMap::new();
    let mut partitioned: BTreeSet<Group> = BTreeSet::new();
    for (&(kind, class, layer), rows) in &groups {
        if class != 0 {
            continue;
        }
        let Some(k) = kinds
            .get(kind)
            .and_then(|k| table.iter().find(|(m, s, _)| *m == set.map && *s == k.subcategory))
            .map(|&(_, _, k)| k as usize)
        else {
            continue;
        };
        if rows.len() < MIN_ROWS_PER_AREA * k {
            continue;
        }
        partitioned.insert((kind, class, layer));
        let pts: Vec<(f64, f64)> = rows.iter().map(|&i| (set.rows[i as usize].lat, set.rows[i as usize].lng)).collect();
        for (inside, centre, radius) in areas(&pts, k) {
            let id = out.areas.len() as u32;
            for &m in &inside {
                out.of_row[rows[m] as usize] = Some(id);
            }
            members.push(inside.iter().map(|&m| rows[m]).collect());
            out.areas.push(Zone { centre, radius, rows: 0 });
            by_kind.entry((kind, layer)).or_default().push(id);
        }
    }

    // 区域种类的其余行，只要落在某个区域里，就并入自己图层上最近的区域。
    for (&(kind, class, layer), rows) in &groups {
        if partitioned.contains(&(kind, class, layer)) {
            continue;
        }
        let Some(sub) = kinds.get(kind).map(|k| k.subcategory.as_str()) else {
            continue;
        };
        let host = hosts
            .iter()
            .find(|(m, s, _, _)| *m == set.map && *s == sub)
            .and_then(|&(_, _, category, subcategory)| kinds.id_of(category, subcategory));
        // 区域会收下位于其某个图层上的行，
        // 所以位于所有图层上的行会落在两种区域里。
        let targets: Vec<u32> = by_kind
            .iter()
            .filter(|((of, on), _)| (*of == kind || Some(*of) == host) && *on & layer != 0)
            .flat_map(|(_, ids)| ids.iter().copied())
            .collect();
        if targets.is_empty() {
            continue;
        }
        for &i in rows {
            let (lat, lng) = (set.rows[i as usize].lat, set.rows[i as usize].lng);
            let mut best = (f64::INFINITY, 0u32);
            for &a in &targets {
                for &m in &members[a as usize] {
                    let d = (set.rows[m as usize].lat - lat).hypot(set.rows[m as usize].lng - lng);
                    if d < best.0 {
                        best = (d, a);
                    }
                }
            }
            let area = &mut out.areas[best.1 as usize];
            let d = (area.centre.0 - lat).hypot(area.centre.1 - lng);
            if d > REACH * area.radius {
                continue;
            }
            area.radius = area.radius.max(d);
            out.of_row[i as usize] = Some(best.1);
            members[best.1 as usize].push(i);
        }
    }
    for (area, rows) in out.areas.iter_mut().zip(&members) {
        area.rows = rows.len() as u32;
    }
    out
}

/// 把 `pts` 最多划分成 `k` 个区域：每个区域的成员、中心与半径。
///
/// Ward 方法先合并最接近的两组，所以每个区域都是紧凑的一团，
/// 而不是某个更大区域的一半。它是确定性的：同样的行得到同样的区域，
/// 所以重新加载地图的行时标记不会移动。
fn areas(pts: &[(f64, f64)], k: usize) -> Vec<(Vec<usize>, (f64, f64), f64)> {
    let n = pts.len();
    if k == 0 || n == 0 {
        return Vec::new();
    }
    // 行数少于区域数：每行自成一个区域。
    if n <= k {
        return (0..n).map(|i| (vec![i], pts[i], 0.0)).collect();
    }
    let labels = labels(pts, k);
    let mut out = Vec::with_capacity(k);
    for label in 0..k {
        let members: Vec<usize> = (0..n).filter(|&i| labels[i] == label).collect();
        if members.is_empty() {
            continue;
        }
        let (mut cy, mut cx) = (0.0, 0.0);
        for &i in &members {
            cy += pts[i].0;
            cx += pts[i].1;
        }
        let centre = (cy / members.len() as f64, cx / members.len() as f64);
        let radius = members
            .iter()
            .map(|&i| (pts[i].0 - centre.0).hypot(pts[i].1 - centre.1))
            .fold(0.0, f64::max);
        out.push((members, centre, radius));
    }
    out
}

/// `pts` 的 Ward 划分为 `k` 组：每个点所属的标号。
///
/// 两组 `A` 与 `B` 的合并代价是 `|A|·|B| / (|A| + |B|) · |centroid(A) − centroid(B)|²`，
/// 保留为该值的两倍，使两个单点的代价就是它们的平方距离。它按乘上规模因子的平方距离
/// 来跟踪，所以一次合并只需对矩阵的一行做 O(n) 的 Lance–Williams 更新。每个组记住自己
/// 最便宜的伙伴，所以找要合并的一对是扫 `n` 个组而不是整个矩阵：一张图的上千行在加载
/// 标记时划分一次，
/// 只要几毫秒。
fn labels(pts: &[(f64, f64)], k: usize) -> Vec<usize> {
    let n = pts.len();
    // `cost[i][j]` 是组 `i` 与 `j` 的合并代价，对称，组消失后为 `INF`。一张扁平的行主序
    // 矩阵：每次合并都会碰到一整行。
    let mut cost = vec![f64::INFINITY; n * n];
    for i in 0..n {
        for j in (i + 1)..n {
            let d = (pts[i].0 - pts[j].0).powi(2) + (pts[i].1 - pts[j].1).powi(2);
            cost[i * n + j] = d;
            cost[j * n + i] = d;
        }
    }
    let mut size = vec![1usize; n];
    let mut alive = vec![true; n];
    let mut parent: Vec<usize> = (0..n).collect();
    // 每个存活组最便宜的伙伴，记为 (代价, 下标)，
    // 以及它的矩阵行自上次查找以来是否变过。
    let mut near = vec![(f64::INFINITY, 0usize); n];
    let mut stale = vec![true; n];
    // 更新要读取的两行，放在循环之外，这样合并时不做任何分配。
    let mut ri = vec![0.0; n];
    let mut rj = vec![0.0; n];

    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }

    fn refresh(i: usize, n: usize, cost: &[f64], alive: &[bool], near: &mut [(f64, usize)]) {
        let row = &cost[i * n..(i + 1) * n];
        let mut best = (f64::INFINITY, 0usize);
        for j in 0..n {
            if j != i && alive[j] && row[j] < best.0 {
                best = (row[j], j);
            }
        }
        near[i] = best;
    }

    for _ in 0..(n - k) {
        // 最便宜的一对。组按下标顺序扫描，平局取下标较小的一对，所以划分结果只取决于
        // 这些点本身。
        let (mut bi, mut bj, mut best) = (0usize, 0usize, f64::INFINITY);
        for i in 0..n {
            if !alive[i] {
                continue;
            }
            if stale[i] {
                refresh(i, n, &cost, &alive, &mut near);
                stale[i] = false;
            }
            let (c, j) = near[i];
            if !c.is_finite() {
                continue;
            }
            let (lo, hi) = (i.min(j), i.max(j));
            if c < best || (c == best && (lo, hi) < (bi, bj)) {
                best = c;
                bi = lo;
                bj = hi;
            }
        }
        if best.is_infinite() {
            break;
        }
        // 把 `bj` 并入 `bi`：Lance–Williams 更新、组大小与并查集。
        let (ni, nj) = (size[bi] as f64, size[bj] as f64);
        let h = best;
        ri.copy_from_slice(&cost[bi * n..(bi + 1) * n]);
        rj.copy_from_slice(&cost[bj * n..(bj + 1) * n]);
        for j in 0..n {
            cost[bi * n + j] = f64::INFINITY;
            cost[j * n + bi] = f64::INFINITY;
        }
        for m in 0..n {
            if alive[m] && m != bi && m != bj {
                let sm = size[m] as f64;
                let v = ((ni + sm) * ri[m] + (nj + sm) * rj[m] - sm * h) / (ni + nj + sm);
                let v = v.max(0.0);
                cost[bi * n + m] = v;
                cost[m * n + bi] = v;
                // `m` 那一行里对应合并后组的条目变了。它记住的伙伴只有在既不是两个被合并
                // 的组之一、
                // 合并后的组也不更便宜（也不以更小的下标同样便宜）时才仍然正确。
                if near[m].1 == bi
                    || near[m].1 == bj
                    || v < near[m].0
                    || (v == near[m].0 && bi < near[m].1)
                {
                    stale[m] = true;
                }
            }
        }
        size[bi] += size[bj];
        alive[bj] = false;
        stale[bi] = true;
        let root = find(&mut parent, bi);
        let other = find(&mut parent, bj);
        parent[other] = root;
    }
    // 标号取各根的下标，按首次出现的顺序重新编号，
    // 使区域以稳定的顺序输出。
    let mut order: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    (0..n)
        .map(|i| {
            let root = find(&mut parent, i);
            let next = order.len();
            *order.entry(root).or_insert(next)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markers::MarkerSet;

    const KINDS: &str = r##"[
      {"category":"containers","subcategory":"raider_cache","zh":"奇袭者箱","priority":6,"default":true,"color":"#f1f3f5"},
      {"category":"containers","subcategory":"hurricane_cache","zh":"飓风物资箱","priority":6,"default":false,"color":"#9ad0ff"},
      {"category":"containers","subcategory":"ammo_crate","zh":"弹药箱","priority":5,"default":true,"color":"#ffa94d"}]"##;

    fn table() -> KindTable {
        KindTable::from_json(KINDS).expect("test kind table parses")
    }

    /// 标记文件的一行。
    fn row(sub: &str, lat: f64, lng: f64, layers: u32, mask: Option<u64>) -> String {
        let mask = mask.map_or(String::new(), |m| format!(r#","eventConditionMask":{m}"#));
        format!(r#"{{"lat":{lat},"lng":{lng},"zlayers":{layers},"category":"containers","subcategory":"{sub}"{mask}}}"#)
    }

    /// `blobs` 个紧凑的方块，每块 `per` 行，相距一千个单位，位于图层 1。
    fn rows(blobs: usize, per: usize, pitch: f64) -> String {
        let mut out = String::from(r#"{"map":"blue-gate","rows":["#);
        for b in 0..blobs {
            for i in 0..per {
                let x = b as f64 * 1000.0 + (i % 3) as f64 * pitch;
                let y = (i / 3) as f64 * pitch;
                out.push_str(&row("raider_cache", y, x, 2, None));
                out.push(',');
            }
        }
        for b in 0..blobs {
            out.push_str(&row("ammo_crate", 5.0, b as f64 * 1000.0 + 3.0, 2, None));
            out.push(',');
        }
        out.pop();
        out.push_str("]}");
        out
    }

    fn set(text: &str) -> MarkerSet {
        MarkerSet::from_json(text, &table()).expect("rows parse")
    }

    fn caches(k: u32) -> Vec<(&'static str, &'static str, u32)> {
        vec![("blue-gate", "raider_cache", k)]
    }

    fn no_hosts() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
        Vec::new()
    }

    #[test]
    fn the_table_holds_only_stated_counts() {
        assert_eq!(areas_of("blue-gate", "raider_cache"), Some(24));
        assert_eq!(areas_of("spaceport", "dig_spot"), Some(17));
        assert_eq!(areas_of("buried-city", "arc_probe"), Some(10));
        assert_eq!(areas_of("blue-gate", "mine"), Some(18));
        assert_eq!(areas_of("riven-tides", "arc_probe"), None, "31 rows for 13 spots: no merge");
        assert_eq!(areas_of("riven-tides", "arc_courier"), None, "14 rows for 12 spots: no merge");
        assert_eq!(areas_of("blue-gate", "ammo_crate"), None, "an object kind is not an area kind");
        assert_eq!(areas_of("stella-montis", "raider_cache"), None, "no stated count for that map");
        assert_eq!(areas_of("pendola-pass", "frozen_raider_cache"), None, "no stated count for that kind");
        assert_eq!(areas_of("nowhere", "raider_cache"), None);
    }

    #[test]
    fn every_row_of_an_area_kind_belongs_to_one_area() {
        let s = set(&rows(4, 9, 10.0));
        let zones = build(&s, &table(), &caches(4), &no_hosts());
        assert_eq!(zones.of_row.len(), s.rows.len());
        assert_eq!(zones.areas.len(), 4, "four blobs, four areas");
        for (i, zone) in zones.of_row.iter().enumerate().take(36) {
            let area = zones.areas[zone.expect("a cache row is in an area") as usize];
            assert_eq!(area.rows, 9);
            assert!(area.radius < 50.0, "an area is its blob, radius {}", area.radius);
            // 区域就在自己的方块上：相距一千个单位，30 以内九行。
            assert!((area.centre.1 - (i / 9) as f64 * 1000.0).abs() < 15.0, "row {i} in {area:?}");
        }
        // 弹药箱是对象：不受影响。
        for i in 36..40 {
            assert_eq!(zones.of_row[i], None);
        }
        // 每个区域都被用到，且各含九行。
        let mut seen = std::collections::HashSet::new();
        for zone in zones.of_row.iter().flatten() {
            seen.insert(*zone);
        }
        assert_eq!(seen.len(), 4, "every area has rows of its own");
        assert_eq!(zones.areas.iter().map(|a| a.rows as usize).sum::<usize>(), 36);
    }

    #[test]
    fn a_kind_without_a_stated_count_is_left_alone() {
        let s = set(&rows(4, 9, 10.0));
        let none = build(&s, &table(), &[], &no_hosts());
        assert!(none.areas.is_empty() && none.of_row.iter().all(Option::is_none));
        let mut other = s.clone();
        other.map = "stella-montis".to_string();
        assert!(build(&other, &table(), &caches(4), &no_hosts()).areas.is_empty());
    }

    #[test]
    fn fewer_rows_than_areas_keeps_every_row() {
        let s = set(&rows(1, 2, 10.0));
        let zones = build(&s, &table(), &caches(24), &no_hosts());
        assert!(zones.areas.is_empty(), "two rows for 24 areas are two places, not a cloud");
        assert!(zones.of_row.iter().all(Option::is_none));
    }

    #[test]
    fn rows_too_few_for_the_stated_areas_are_not_merged() {
        // 30 行对 24 个区域：每个区域不到三行，所以每行都保持为一个独立的地点。
        let s = set(&rows(3, 10, 10.0));
        let zones = build(&s, &table(), &caches(24), &no_hosts());
        assert!(zones.areas.is_empty());
        assert!(zones.of_row.iter().all(Option::is_none));
    }

    #[test]
    fn an_event_row_joins_the_area_it_lies_in() {
        let s = set(&rows(4, 9, 10.0));
        // 一行事件行在第一个方块内，一行远离所有方块。
        let text = set(&format!(
            r#"{{"map":"blue-gate","rows":[{},{}]}}"#,
            row("raider_cache", 5.0, 5.0, 2, Some(8)),
            row("raider_cache", 500.0, 500.0, 2, Some(8)),
        ));
        let mut all = s.clone();
        all.rows.extend(text.rows.iter().copied());
        all.strings = text.strings.clone();
        all.zones = Zones::default();
        let zones = build(&all, &table(), &caches(4), &no_hosts());
        let inside = zones.of_row[40].expect("the row inside the blob is in its area");
        let area = zones.areas[inside as usize];
        assert!((area.centre.1 - 0.0).abs() < 15.0, "it joined the first blob, not another: {area:?}");
        assert_eq!(area.rows, 10, "the area holds its nine rows and the event row");
        assert_eq!(zones.of_row[41], None, "a row far from every area stays a marker of its own");
    }

    #[test]
    fn rows_of_another_layer_are_not_put_in_an_area_of_this_one() {
        let s = set(&rows(4, 9, 10.0));
        let extra = set(&format!(
            r#"{{"map":"blue-gate","rows":[{},{}]}}"#,
            // 在第一个方块下方、另一图层上；以及一行在所有图层上。
            row("raider_cache", 5.0, 5.0, 1, None),
            row("raider_cache", 6.0, 6.0, u32::MAX, None),
        ));
        let mut all = s.clone();
        all.rows.extend(extra.rows.iter().copied());
        all.strings = extra.strings.clone();
        all.zones = Zones::default();
        let zones = build(&all, &table(), &caches(4), &no_hosts());
        assert_eq!(zones.areas.len(), 4, "the other layer's row is not an area of its own");
        assert_eq!(zones.of_row[40], None, "a row on the other layer is not in a surface area");
        let both = zones.areas[zones.of_row[41].expect("a row on every layer lies in the area under it") as usize];
        assert!((both.centre.1 - 0.0).abs() < 15.0 && both.rows == 10, "{both:?}");
    }

    #[test]
    fn a_host_kind_shares_the_areas_of_its_host() {
        let s = set(&rows(4, 9, 10.0));
        let extra = set(&format!(
            r#"{{"map":"blue-gate","rows":[{},{}]}}"#,
            row("hurricane_cache", 5.0, 5.0, 2, Some(4096)),
            row("hurricane_cache", 900.0, 1900.0, 2, Some(4096)),
        ));
        let mut all = s.clone();
        all.rows.extend(extra.rows.iter().copied());
        all.strings = extra.strings.clone();
        all.zones = Zones::default();
        let hosts = vec![("blue-gate", "hurricane_cache", "containers", "raider_cache")];
        let zones = build(&all, &table(), &caches(4), &hosts);
        let area = zones.areas[zones.of_row[40].expect("in an area") as usize];
        assert!((area.centre.1 - 0.0).abs() < 15.0 && area.rows == 10, "{area:?}");
        assert_eq!(zones.of_row[41], None, "too far from the nearest area: its own marker");
        // 没有宿主关系时这些行不受处理。
        let alone = build(&all, &table(), &caches(4), &no_hosts());
        assert_eq!(alone.of_row[40], None);
    }

    /// 朴素算法：每次合并都扫整个矩阵。
    /// 带缓存的算法必须与它完全一致，平局也包括在内。
    fn naive_labels(pts: &[(f64, f64)], k: usize) -> Vec<usize> {
        let n = pts.len();
        let mut cost = vec![f64::INFINITY; n * n];
        for i in 0..n {
            for j in (i + 1)..n {
                let d = (pts[i].0 - pts[j].0).powi(2) + (pts[i].1 - pts[j].1).powi(2);
                cost[i * n + j] = d;
                cost[j * n + i] = d;
            }
        }
        let mut size = vec![1usize; n];
        let mut alive = vec![true; n];
        let mut parent: Vec<usize> = (0..n).collect();
        fn find(parent: &mut [usize], mut x: usize) -> usize {
            while parent[x] != x {
                parent[x] = parent[parent[x]];
                x = parent[x];
            }
            x
        }
        for _ in 0..(n - k) {
            let (mut bi, mut bj, mut best) = (0usize, 0usize, f64::INFINITY);
            for i in 0..n {
                if !alive[i] {
                    continue;
                }
                let row = &cost[i * n..(i + 1) * n];
                for j in (i + 1)..n {
                    if alive[j] && row[j] < best {
                        best = row[j];
                        bi = i;
                        bj = j;
                    }
                }
            }
            if best.is_infinite() {
                break;
            }
            let (ni, nj) = (size[bi] as f64, size[bj] as f64);
            let h = best;
            let (ri, rj) = (cost[bi * n..(bi + 1) * n].to_vec(), cost[bj * n..(bj + 1) * n].to_vec());
            for j in 0..n {
                cost[bi * n + j] = f64::INFINITY;
                cost[j * n + bi] = f64::INFINITY;
            }
            for m in 0..n {
                if alive[m] && m != bi && m != bj {
                    let sm = size[m] as f64;
                    let v = ((ni + sm) * ri[m] + (nj + sm) * rj[m] - sm * h) / (ni + nj + sm);
                    let v = v.max(0.0);
                    cost[bi * n + m] = v;
                    cost[m * n + bi] = v;
                }
            }
            size[bi] += size[bj];
            alive[bj] = false;
            let root = find(&mut parent, bi);
            let other = find(&mut parent, bj);
            parent[other] = root;
        }
        let mut order: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
        (0..n)
            .map(|i| {
                let root = find(&mut parent, i);
                let next = order.len();
                *order.entry(root).or_insert(next)
            })
            .collect()
    }

    #[test]
    fn the_cached_partition_is_the_plain_one() {
        // 点阵：许多对的距离都相同，所以每次合并都是平局。
        let pts: Vec<(f64, f64)> = (0..11).flat_map(|y| (0..13).map(move |x| (y as f64 * 7.0, x as f64 * 7.0))).collect();
        for k in [1, 2, 9, 17, 143] {
            assert_eq!(labels(&pts, k), naive_labels(&pts, k), "k = {k}");
        }
        // 排在一条线上的点，其中一组的便宜伙伴在每次合并时都会变。
        let line: Vec<(f64, f64)> = (0..60).map(|i| (0.0, i as f64 * 3.0 + (i % 5) as f64)).collect();
        for k in [1, 3, 12] {
            assert_eq!(labels(&line, k), naive_labels(&line, k), "k = {k}");
        }
    }

    #[test]
    fn the_cached_partition_is_the_plain_one_on_any_points() {
        // 方块、平局与重复位置，来自我们自己的生成器，
        // 使每次运行的点都相同。
        // 悄悄失效的伙伴缓存会合并出朴素算法不会先合并的一对。
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |bound: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % bound
        };
        let pts: Vec<(f64, f64)> = (0..150)
            .map(|i| ((i % 6) as f64 * 400.0 + (next(12) as f64) * 3.0, (next(8) as f64) * 2.0))
            .collect();
        for k in [1, 2, 5, 13, 40, 149] {
            assert_eq!(labels(&pts, k), naive_labels(&pts, k), "k = {k}");
        }
        // 散布在一个正方形内的点，没有两点在同一位置。
        let spread: Vec<(f64, f64)> = (0..90).map(|_| (next(997) as f64, next(991) as f64)).collect();
        for k in [1, 3, 17, 89] {
            assert_eq!(labels(&spread, k), naive_labels(&spread, k), "k = {k}");
        }
    }

    #[test]
    fn the_partition_is_the_same_every_time_and_never_mixes_blobs() {
        // Ward 方法存在平局；结果不能取决于平局怎么打破，
        // 否则重新加载地图的行时标记会跳动。
        let s = set(&rows(6, 12, 7.0));
        let counts = [("blue-gate", "raider_cache", 6)];
        let a = build(&s, &table(), &counts, &no_hosts());
        let b = build(&s, &table(), &counts, &no_hosts());
        assert_eq!(a, b);
        assert_eq!(a.areas.len(), 6);
        for (i, zone) in a.of_row.iter().enumerate().take(72) {
            let area = a.areas[zone.expect("a cache row is in an area") as usize];
            assert!((area.centre.1 - (i / 12) as f64 * 1000.0).abs() < 15.0, "row {i} in {area:?}");
        }
        // 区域比方块多：方块被拆开，绝不跨越间隙合并。
        let split = build(&s, &table(), &caches(24), &no_hosts());
        assert_eq!(split.areas.len(), 24);
        for (i, zone) in split.of_row.iter().enumerate().take(72) {
            let area = split.areas[zone.expect("a cache row is in an area") as usize];
            assert!((area.centre.1 - (i / 12) as f64 * 1000.0).abs() < 15.0, "row {i} in {area:?}");
        }
    }
}
