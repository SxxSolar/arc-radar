//! 国服官方事件排期与标记的事件可见性。
//!
//! 排期来自官方工具页面调用的公开接口
//! （`arc-api.qq.com/.../getMapEventList`）。它列出的是每张地图排了哪些事件，而不是某场
//! 对局实际抽到了什么，所以只在事件期间出现的标记可能差一个事件。
//!
//! 事件排期来自国服官方接口；事件位表与点位文件里的事件掩码同一位号。

use serde::Deserialize;

/// 事件来源当前是什么状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// 排期接口有应答，且列出了事件。
    Schedule,
    /// 排期接口有应答，但玩家正在为下一批事件投票，列表里没有事件。
    Voting,
    /// 排期接口连不上，或应答无法理解。
    Unavailable,
}

/// 一张地图上一个已排期（或手工配置）的事件。
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    /// 地图 id；适用于所有地图的手工事件为 `""`。
    pub map: String,
    /// 事件规范名，[`event_bits`] 的键。
    pub name: String,
    /// 国服列表给出的事件名；保留它，面板才能显示没能对应上的事件。
    pub cn_name: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub manual: bool,
}

/// 最近一次排期应答；没有时为一个空的替身。
#[derive(Clone, Debug, PartialEq)]
pub struct Schedule {
    /// `data.serverTime`：排期所相对的服务器时钟。
    pub server_time_ms: i64,
    pub vote_counting: bool,
    pub ongoing: Vec<Event>,
    pub upcoming: Vec<Event>,
    /// 取数时的 Unix 秒，即缓存的年龄。
    pub fetched: f64,
    /// 只有 [`Schedule::unavailable`] 为 false：请求失败了，所以什么都不知道。`parse`
    /// 总是得到 true。为 false 时，[`state`](Self::state) 是 [`Source::Unavailable`]，
    /// [`message`](Self::message) 会说明这一点。
    pub reachable: bool,
}

#[derive(Deserialize)]
struct CnResponse {
    code: i64,
    data: Option<CnData>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CnData {
    #[serde(default)]
    server_time: i64,
    /// 接口对空列表发的是 `null` 而不是 `[]`。
    #[serde(default)]
    ongoing: Option<Vec<CnEntry>>,
    #[serde(default)]
    upcoming: Option<Vec<CnEntry>>,
    #[serde(default)]
    vote_counting: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CnEntry {
    #[serde(default)]
    map_id: String,
    #[serde(default)]
    event_name: String,
    #[serde(default)]
    event_name_en: String,
    #[serde(default)]
    start_time: i64,
    #[serde(default)]
    end_time: i64,
}

impl Schedule {
    /// 解析国服应答。
    /// 地图 id 未知的条目被丢弃；事件名没有规范名对应的条目保留国服名字，
    /// 以便 [`unknown_names`](Self::unknown_names) 报告。
    pub fn parse(body: &str, fetched: f64) -> Result<Self, String> {
        let resp: CnResponse =
            serde_json::from_str(body).map_err(|e| format!("事件排期回包无法解析: {e}"))?;
        if resp.code != 0 {
            return Err(format!("事件排期接口返回 code {}", resp.code));
        }
        let data = resp.data.ok_or("事件排期回包缺少 data")?;
        Ok(Self {
            server_time_ms: data.server_time,
            vote_counting: data.vote_counting.unwrap_or(false),
            ongoing: entries(data.ongoing.as_deref().unwrap_or_default()),
            upcoming: entries(data.upcoming.as_deref().unwrap_or_default()),
            fetched,
            reachable: true,
        })
    }

    /// 请求失败时的替身：什么都不知道，所以只显示常驻标记。
    pub fn unavailable(fetched: f64) -> Self {
        Self {
            server_time_ms: 0,
            vote_counting: false,
            ongoing: Vec::new(),
            upcoming: Vec::new(),
            fetched,
            reachable: false,
        }
    }

    /// 把配置的事件名与排期取并集：每个名字只要某张地图的事件表认识，就得到一个始终
    /// 进行中的事件。没有哪张地图认识的名字被忽略 —— 调用方把它的配置列表与结果比较，
    /// 以报告被丢弃的那些。
    pub fn with_manual(mut self, manual: &[String]) -> Self {
        for name in manual {
            let name = name.trim();
            if MAPS.iter().any(|m| event_bits(m).iter().any(|(n, _)| *n == name)) {
                self.ongoing.push(Event {
                    map: String::new(),
                    name: name.to_string(),
                    cn_name: name.to_string(),
                    start_ms: i64::MIN,
                    end_ms: i64::MAX,
                    manual: true,
                });
            }
        }
        self
    }

    /// 请求失败时为 `Unavailable`；玩家正在为下一批事件投票、应答里没有已排期事件时为
    /// `Voting`（手工配置的事件不改变来源的状态）；
    /// 其余为 `Schedule`。
    pub fn state(&self) -> Source {
        let scheduled = |list: &[Event]| list.iter().any(|e| !e.manual);
        if !self.reachable {
            Source::Unavailable
        } else if self.vote_counting && !scheduled(&self.ongoing) && !scheduled(&self.upcoming) {
            Source::Voting
        } else {
            Source::Schedule
        }
    }

    /// 当前状态对应的托盘 / 面板文案。
    pub fn message(&self) -> &'static str {
        match self.state() {
            Source::Schedule => "按排期显示事件",
            Source::Voting => "排期投票中，暂只显示常驻点位",
            Source::Unavailable => "事件排期不可用，暂只显示常驻点位",
        }
    }

    /// `now_ms` 时在 `map` 上进行中的事件，加上手工事件（手工事件没有时间窗，适用于
    /// 每张地图）。
    ///
    /// 起决定作用的是时间窗，而不是接口把条目归在哪个列表下：已经开始却仍被归为即将
    /// 开始的事件不能从面板里消失。
    pub fn active(&self, map: &str, now_ms: i64) -> Vec<Event> {
        self.windowed(map, now_ms, true)
    }

    /// `map` 上在 `now_ms` 时尚未开始的事件。
    pub fn upcoming(&self, map: &str, now_ms: i64) -> Vec<Event> {
        self.windowed(map, now_ms, false)
    }

    /// 进行中的事件里，该地图事件表认识的那些事件的位下标（[`event_bits`]`(map)` 的）。
    pub fn active_bits(&self, map: &str, now_ms: i64) -> Vec<u8> {
        let table = event_bits(map);
        let mut bits: Vec<u8> = self
            .active(map, now_ms)
            .iter()
            .filter_map(|e| table.iter().find(|(n, _)| *n == e.name).map(|(_, b)| *b))
            .collect();
        bits.sort_unstable();
        bits.dedup();
        bits
    }

    /// 进行中的事件里，该地图事件表不认识的那些事件的国服名。
    pub fn unknown_names(&self, map: &str, now_ms: i64) -> Vec<String> {
        let table = event_bits(map);
        let mut names: Vec<String> = self
            .active(map, now_ms)
            .iter()
            .filter(|e| !table.iter().any(|(n, _)| *n == e.name))
            .map(|e| e.cn_name.clone())
            .collect();
        names.dedup();
        names
    }

    /// `map` 上时间窗包含 `now_ms`（`live`）或在它之后开始的事件。
    ///
    /// 手工事件没有时间窗：它始终进行中，且永远不是即将开始。它占位用的时间戳
    /// （`i64::MIN` / `i64::MAX`）会让任何由它们算出的倒计时溢出。
    fn windowed(&self, map: &str, now_ms: i64, live: bool) -> Vec<Event> {
        let mut out: Vec<Event> = Vec::new();
        for e in self.ongoing.iter().chain(self.upcoming.iter()) {
            let on_map = if e.manual {
                live
            } else {
                e.map == map && if live { e.start_ms <= now_ms && now_ms < e.end_ms } else { now_ms < e.start_ms }
            };
            // 同一条目可能同时被归在两个列表下；面板只显示一次。
            if on_map && !out.contains(e) {
                out.push(e.clone());
            }
        }
        out
    }
}

fn entries(list: &[CnEntry]) -> Vec<Event> {
    list.iter()
        .filter_map(|e| {
            let map = cn_map(e.map_id.trim())?;
            let en = e.event_name_en.trim();
            let cn = e.event_name.trim();
            let cn_name = if cn.is_empty() { en.to_string() } else { cn.to_string() };
            Some(Event {
                map: map.to_string(),
                name: cn_event(en).to_string(),
                cn_name,
                start_ms: e.start_time,
                end_ms: e.end_time,
                manual: false,
            })
        })
        .collect()
}

/// 国服 `mapId` → 我们的地图 id。Pendola Pass 没有国服 id。
pub fn cn_map(cn_map_id: &str) -> Option<&'static str> {
    Some(match cn_map_id {
        "TheDam" => "dam",
        "Spaceport" => "spaceport",
        "BuriedCity" => "buried-city",
        "TheBlueGate" => "blue-gate",
        "MountainCompound" | "UnknownDestination" => "stella-montis",
        "RivenTides" => "riven-tides",
        _ => return None,
    })
}

/// 国服 `eventNameEn` → 事件规范名；国服列表对九个事件用的是自己的英文名，
/// 其余名字双方一致。
///
/// 首尾空白不算名字的一部分：列表发来的 `"Harvest Season "` 带一个尾随空格
/// （2026-12-12 实测），
/// 否则它永远匹配不上公开表，该事件自带的标记也就永远不显示。
pub fn cn_event(cn_event_name_en: &str) -> &str {
    match cn_event_name_en.trim() {
        "Wind Storm" => "Hurricane",
        "Huskus Pocus" => "Husk Graveyard",
        "Landing Probes" => "Prospecting Probes",
        "Harvest Season" => "Lush Blooms",
        "Spearmint" => "Matriarch",
        "Cache Them All" => "Uncovered Caches",
        "Extractor" => "Close Scrutiny",
        "Tower Defence" => "Launch Tower Loot",
        "Buried Treasure" => "Beachcombing",
        other => other,
    }
}

/// 事件的国服显示名 → 它的规范名。
///
/// 图例的事件行显示国服显示名。当前排期列出了该事件时，用的是它自己的条目
/// （其中带规范名）；这张表覆盖排期没有列出它的情况 —— 轮换陈旧或不同 ——
/// 取自国服列表在 2026-12-14 发来的对应关系。
/// 排期从未出现过的名字不做猜测。
pub fn cn_event_name(cn: &str) -> Option<&'static str> {
    Some(match cn.trim() {
        "收获季节" => "Lush Blooms",
        "安保协议" => "Secured Grounds",
        "电磁风暴" => "Electromagnetic Storm",
        "数据猎取" => "Data Retrieval",
        "信号追踪" => "MetalDetector",
        "全域戒备" => "ARCPatrol",
        "收割者" => "Harvester",
        "“族母”" => "Matriarch",
        "绝境族母" => "SpearmintHell",
        "严密排查" => "Close Scrutiny",
        "机械坟场" => "Husk Graveyard",
        "夜间奇袭" => "Night Raid",
        "海滩拾荒点" => "Beachcombing",
        "鸟城" => "Bird City",
        _ => return None,
    })
}

const DAM: &[(&str, u8)] = &[
    ("ARC Frigate", 16),
    ("Prospecting Probes", 1),
    ("Harvester", 2),
    ("Uncovered Caches", 3),
    ("Husk Graveyard", 4),
    ("Electromagnetic Storm", 5),
    ("Lush Blooms", 6),
    ("Night Raid", 7),
    ("Matriarch", 8),
    ("Cold Snap", 9),
    ("Hurricane", 12),
    ("Close Scrutiny", 14),
];
const SPACEPORT: &[(&str, u8)] = &[
    ("ARC Frigate", 16),
    ("Prospecting Probes", 1),
    ("Harvester", 2),
    ("Uncovered Caches", 3),
    ("Husk Graveyard", 4),
    ("Launch Tower Loot", 5),
    ("Lush Blooms", 6),
    ("Night Raid", 7),
    ("Electromagnetic Storm", 8),
    ("Hidden Bunker", 9),
    ("Matriarch", 10),
    ("Cold Snap", 11),
    ("Hurricane", 12),
    ("Close Scrutiny", 14),
];
const BURIED_CITY: &[(&str, u8)] = &[
    ("ARC Frigate", 16),
    ("Prospecting Probes", 1),
    ("Uncovered Caches", 3),
    ("Husk Graveyard", 4),
    ("Lush Blooms", 6),
    ("Night Raid", 7),
    ("Cold Snap", 8),
    ("Hurricane", 12),
    ("Close Scrutiny", 14),
];
const BLUE_GATE: &[(&str, u8)] = &[
    ("ARC Frigate", 16),
    ("Harvester", 2),
    ("Uncovered Caches", 3),
    ("Husk Graveyard", 4),
    ("Lush Blooms", 6),
    ("Night Raid", 7),
    ("Electromagnetic Storm", 8),
    ("Cold Snap", 9),
    ("Matriarch", 10),
    ("Hurricane", 12),
    ("Locked Gate", 13),
    ("Close Scrutiny", 14),
];
const STELLA_MONTIS: &[(&str, u8)] = &[("Night Raid", 7)];
const RIVEN_TIDES: &[(&str, u8)] = &[("Night Raid", 7), ("Beachcombing", 15)];
const PENDOLA_PASS: &[(&str, u8)] = &[("Night Raid", 7), ("ARC Frigate", 16), ("Redirection", 17)];

/// 所有带有事件表的地图。
const MAPS: [&str; 7] = [
    "dam",
    "spaceport",
    "buried-city",
    "blue-gate",
    "stella-montis",
    "riven-tides",
    "pendola-pass",
];

/// 事件位表：每张地图上，事件名 → 标记 `eventConditionMask` 的位下标。
/// 第 0 位是「无事件」；没有掩码的标记始终存在。未知的地图没有事件表，所以它的标记
/// 都不按事件过滤。
///
/// Pendola Pass 的第 18 位（872 行，`snowblind_*`）是故意不映射的：它的事件未获确认，
/// 而未映射的位绝不能隐藏标记。
///
/// 2026-12-20 复核：公开排期里 Snowblind 与 Ceasefire 都在彭多拉山口，但位映射
/// （`eventConditions`）取不到，位 18 属于哪一个仍无法确定。国服排期覆盖 6 张图、独缺
/// FrozenTrail，所以即便映射了也永远判不出该事件 —— 详见 `docs/KINDS.md` 的备注。
pub fn event_bits(map: &str) -> &'static [(&'static str, u8)] {
    match map {
        "dam" => DAM,
        "spaceport" => SPACEPORT,
        "buried-city" => BURIED_CITY,
        "blue-gate" => BLUE_GATE,
        "stella-montis" => STELLA_MONTIS,
        "riven-tides" => RIVEN_TIDES,
        "pendola-pass" => PENDOLA_PASS,
        _ => &[],
    }
}

const fn bits_of(table: &[(&str, u8)]) -> u64 {
    let mut mask = 0u64;
    let mut i = 0;
    while i < table.len() {
        mask |= 1 << table[i].1;
        i += 1;
    }
    mask
}

/// 某张地图的事件表命名过的事件位。这个集合之外的位（Pendola Pass 第 18 位）属于
/// 没有任何地图确认过的事件。
const KNOWN_BITS: u64 = bits_of(DAM)
    | bits_of(SPACEPORT)
    | bits_of(BURIED_CITY)
    | bits_of(BLUE_GATE)
    | bits_of(STELLA_MONTIS)
    | bits_of(RIVEN_TIDES)
    | bits_of(PENDOLA_PASS);

/// 只在某一个事件期间存在的标记子类别，不论其掩码怎么写。
pub fn event_only(subcategory: &str) -> Option<&'static str> {
    match subcategory {
        "snow_pile" => Some("Cold Snap"),
        _ => None,
    }
}

/// `active_bits` 进行中时，带 `mask` 的标记是否显示。
///
/// 没有掩码 → 始终显示。第 0 位（「无事件」）→ 始终显示。否则当掩码中含有某个进行中的
/// 位时显示；当掩码指向一个已知但未在进行的事件时隐藏。没有哪张地图的事件表命名过的位
/// 会被放进 `unknown`（调用方记录一次），且绝不隐藏标记：我们叫不出名字的事件不能让
/// 标记消失。
///
/// 这个函数没有地图参数，所以这里的「已知」是指某张地图已知；
/// [`markers::select`](crate::markers::select) 会把它收窄到该地图自己的事件表。
pub fn visible(mask: Option<u64>, active_bits: &[u8], unknown: &mut Vec<u8>) -> bool {
    let Some(mask) = mask else { return true };
    if mask & 1 != 0 {
        return true;
    }
    if active_bits.iter().any(|b| *b < 64 && mask & (1 << b) != 0) {
        return true;
    }
    let mut hides = mask == 0;
    for bit in 1..64u8 {
        if mask & (1 << bit) == 0 {
            continue;
        }
        if KNOWN_BITS & (1 << bit) != 0 {
            hides = true;
        } else if !unknown.contains(&bit) {
            unknown.push(bit);
        }
    }
    !hides
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-11 投票期间的应答。
    const VOTING: &str = r#"{"requestId":"b8b0","code":0,"data":{"area":"1","serverTime":1796928904627,"ongoing":[],"upcoming":[],"maps":{},"voteCounting":true}}"#;

    const TWO_MAPS: &str = r#"{"code":0,"data":{"serverTime":1000,"voteCounting":false,
        "ongoing":[
          {"mapId":"TheDam","eventName":"夜间奇袭","eventNameEn":"Night Raid","startTime":900,"endTime":2000},
          {"mapId":"TheDam","eventName":"寒潮","eventNameEn":"Cold Snap","startTime":900,"endTime":2000},
          {"mapId":"TheBlueGate","eventName":"飓风","eventNameEn":"Wind Storm","startTime":900,"endTime":2000},
          {"mapId":"Nowhere","eventName":"寒潮","eventNameEn":"Cold Snap","startTime":900,"endTime":2000},
          {"mapId":"TheDam","eventName":"某活动","eventNameEn":"Mystery Event","startTime":900,"endTime":2000},
          {"mapId":"TheDam","eventName":"收割者","eventNameEn":"Harvester","startTime":900,"endTime":2000}],
        "upcoming":[
          {"mapId":"TheDam","eventName":"收割者","eventNameEn":"Harvester","startTime":1500,"endTime":3000},
          {"mapId":"TheDam","eventName":"寒潮","eventNameEn":"Cold Snap","startTime":900,"endTime":2000},
          {"mapId":"TheBlueGate","eventName":"上锁的大门","eventNameEn":"Locked Gate","startTime":1500,"endTime":3000}]}}"#;

    #[test]
    fn the_voting_period_is_not_a_failure() {
        let s = Schedule::parse(VOTING, 1796928904.0).expect("voting response parses");
        assert_eq!(s.state(), Source::Voting);
        assert_eq!(s.message(), "排期投票中，暂只显示常驻点位");
        assert!(s.vote_counting && s.ongoing.is_empty() && s.upcoming.is_empty());
        assert_eq!(s.server_time_ms, 1_796_928_904_627);
        assert!(s.active("dam", s.server_time_ms).is_empty());
    }

    #[test]
    fn a_synthetic_schedule_splits_by_map_and_window() {
        let s = Schedule::parse(TWO_MAPS, 0.0).expect("schedule parses");
        assert_eq!(s.state(), Source::Schedule);
        assert_eq!(s.message(), "按排期显示事件");

        let dam = s.active("dam", 1000);
        let names: Vec<&str> = dam.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            ["Night Raid", "Cold Snap", "Mystery Event", "Harvester"],
            "unknown map dropped, an entry filed as upcoming but already live is kept once"
        );
        assert!(dam.iter().all(|e| !e.manual && e.map == "dam"));

        let blue = s.active("blue-gate", 1000);
        assert_eq!(blue.len(), 1);
        assert_eq!(blue[0].name, "Hurricane", "the CN rename resolves");
        assert_eq!(blue[0].cn_name, "飓风");

        assert_eq!(s.active_bits("dam", 1000), [2, 7, 9]);
        assert_eq!(s.active_bits("blue-gate", 1000), [12]);
        assert_eq!(s.active_bits("riven-tides", 1000), Vec::<u8>::new());

        assert_eq!(s.unknown_names("dam", 1000), ["某活动"]);
        assert!(s.unknown_names("blue-gate", 1000).is_empty());

        let up = s.upcoming("dam", 1000);
        assert_eq!(up.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["Harvester"]);
        assert_eq!(s.upcoming("blue-gate", 1000)[0].name, "Locked Gate");
        assert!(s.upcoming("spaceport", 1000).is_empty());
        let late = s.active("dam", 2000);
        let late: Vec<&str> = late.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(late, ["Harvester"], "the window is half open: entries ending at 2000 are over");
    }

    #[test]
    fn an_unreachable_source_says_so() {
        let s = Schedule::unavailable(12.5);
        assert_eq!(s.state(), Source::Unavailable);
        assert_eq!(s.message(), "事件排期不可用，暂只显示常驻点位");
        assert!(!s.reachable && !s.vote_counting);
        assert!(s.active("dam", 0).is_empty() && s.active_bits("dam", 0).is_empty());
        // 即使是读起来像「投票中」的应答，一旦请求失败也是不可用。
        let mut lost = Schedule::parse(VOTING, 0.0).expect("parses");
        lost.reachable = false;
        assert_eq!(lost.state(), Source::Unavailable);
    }

    #[test]
    fn a_bad_answer_is_an_error() {
        assert!(Schedule::parse("{\"code\":0,\"data\":{", 0.0).is_err(), "malformed JSON");
        assert!(Schedule::parse("{\"code\":0}", 0.0).is_err(), "no data");
        assert!(
            Schedule::parse("{\"code\":0,\"data\":{\"serverTime\":1,\"ongoing\":null,\"upcoming\":null,\"voteCounting\":true}}", 0.0)
                .is_ok(),
            "null lists are empty lists"
        );
        assert!(Schedule::parse("{\"code\":500,\"data\":{\"serverTime\":1}}", 0.0).is_err(), "code != 0");
    }

    #[test]
    fn cn_ids_and_names_map_to_the_public_ones() {
        assert_eq!(cn_map("UnknownDestination"), Some("stella-montis"));
        assert_eq!(cn_map("MountainCompound"), Some("stella-montis"));
        assert_eq!(cn_map("TheDam"), Some("dam"));
        assert_eq!(cn_map("PendolaPass"), None, "Pendola Pass has no CN id");
        assert_eq!(cn_event("Wind Storm"), "Hurricane");
        assert_eq!(cn_event("Buried Treasure"), "Beachcombing");
        assert_eq!(cn_event("Night Raid"), "Night Raid");
        assert_eq!(cn_event("Harvest Season "), "Lush Blooms", "the trailing space is not part of the name");
    }

    /// 2026-12-12 的应答：国服列表发来的 `"Harvest Season "` 带一个尾随空格，
    /// 于是该事件永远匹配不上公开表，它自带的标记也从未显示。
    #[test]
    fn a_name_with_surrounding_whitespace_still_resolves() {
        let body = r#"{"code":0,"data":{"serverTime":1000,"voteCounting":false,
            "ongoing":[{"mapId":"TheBlueGate","eventName":" 收获季节 ","eventNameEn":"Harvest Season ","startTime":900,"endTime":2000}],
            "upcoming":[]}}"#;
        let s = Schedule::parse(body, 0.0).expect("parses");
        let live = s.active("blue-gate", 1000);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].name, "Lush Blooms");
        assert_eq!(live[0].cn_name, "收获季节");
        assert_eq!(s.active_bits("blue-gate", 1000), [6]);
        assert!(s.unknown_names("blue-gate", 1000).is_empty());
    }

    #[test]
    fn the_event_tables_match_the_public_data() {
        assert_eq!(event_bits("dam").len(), 12);
        assert_eq!(event_bits("spaceport").len(), 14);
        assert_eq!(event_bits("buried-city").len(), 9);
        assert_eq!(event_bits("blue-gate").len(), 12);
        assert_eq!(event_bits("stella-montis"), [("Night Raid", 7)]);
        assert_eq!(event_bits("riven-tides"), [("Night Raid", 7), ("Beachcombing", 15)]);
        assert_eq!(event_bits("pendola-pass").len(), 3);
        assert!(
            event_bits("pendola-pass").iter().all(|(_, b)| *b != 18),
            "bit 18 is unconfirmed and stays unmapped"
        );
        assert!(event_bits("no-such-map").is_empty());
        assert_eq!(
            event_bits("blue-gate").iter().find(|(n, _)| *n == "Locked Gate"),
            Some(&("Locked Gate", 13))
        );
        assert_eq!(event_only("snow_pile"), Some("Cold Snap"));
        assert_eq!(event_only("dig_spot"), None);
    }

    #[test]
    fn manual_events_are_unioned_with_the_schedule() {
        let manual = ["Cold Snap".to_string(), "No Such Event".to_string(), "Redirection".to_string()];
        let s = Schedule::parse(TWO_MAPS, 0.0).expect("parses").with_manual(&manual);
        let dam = s.active("dam", 0);
        let added: Vec<&Event> = dam.iter().filter(|e| e.manual).collect();
        assert_eq!(added.len(), 2, "only the names some map knows are added");
        assert_eq!(added.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["Cold Snap", "Redirection"]);
        assert!(added.iter().all(|e| e.start_ms == i64::MIN && e.end_ms == i64::MAX && e.map.is_empty()));
        assert_eq!(s.active("pendola-pass", 0).len(), 2, "a manual event applies to every map");
        assert_eq!(s.active_bits("dam", 0), [9], "Redirection is not in Dam's table");
        assert_eq!(s.active_bits("pendola-pass", 0), [17]);
        assert_eq!(s.unknown_names("dam", 0), ["Redirection"], "a manual event Dam's table lacks is reported, not filtered");

        let voting = Schedule::parse(VOTING, 0.0).expect("parses").with_manual(&manual);
        assert_eq!(voting.state(), Source::Voting, "a manual event does not make the source a schedule");
        assert_eq!(voting.active("dam", 0).len(), 2);
    }

    #[test]
    fn a_manual_event_is_live_and_never_upcoming() {
        let s = Schedule::parse(TWO_MAPS, 0.0).expect("parses").with_manual(&["Cold Snap".to_string()]);
        assert!(s.active("dam", 1000).iter().any(|e| e.manual));
        assert!(
            s.upcoming("dam", 1000).iter().all(|e| !e.manual),
            "{:?}",
            s.upcoming("dam", 1000)
        );
        assert!(s.upcoming("pendola-pass", 1000).is_empty(), "a manual event has no start to wait for");
    }

    #[test]
    fn a_marker_is_visible_unless_a_known_event_bit_says_otherwise() {
        let mut unknown = Vec::new();
        assert!(visible(None, &[9], &mut unknown));
        assert!(visible(Some(1), &[], &mut unknown), "bit 0 is 'no event'");
        assert!(visible(Some(1 << 9), &[9], &mut unknown));
        assert!(!visible(Some(1 << 9), &[7], &mut unknown));
        assert!(!visible(Some(1 << 9), &[], &mut unknown));
        assert!(!visible(Some(0), &[], &mut unknown), "an empty mask is not 'no mask'");
        assert!(!visible(Some(1 << 13), &[], &mut unknown), "Locked Gate is known to Blue Gate");
        assert!(unknown.is_empty());

        // Pendola Pass 第 18 位：未映射、被报告，且不隐藏标记。
        assert!(visible(Some(1 << 18), &[], &mut unknown));
        assert_eq!(unknown, [18]);
        assert!(visible(Some(1 << 18), &[], &mut unknown), "reported once");
        assert!(visible(Some(1 << 18), &[7], &mut unknown));
        assert!(!visible(Some((1 << 18) | (1 << 9)), &[], &mut unknown), "a known inactive bit does hide");
        assert_eq!(unknown, [18]);
        assert!(visible(Some((1 << 18) | (1 << 9)), &[9], &mut unknown));
    }

    #[test]
    fn cn_display_names_map_to_the_public_event_names() {
        // 图例的事件行显示国服显示名；这张表来自国服列表。
        assert_eq!(cn_event_name("收获季节"), Some("Lush Blooms"));
        assert_eq!(cn_event_name("“族母”"), Some("Matriarch"));
        assert_eq!(cn_event_name("安保协议"), Some("Secured Grounds"));
        assert_eq!(cn_event_name("绝境族母"), Some("SpearmintHell"));
        // 图例的种类行不是事件。
        assert_eq!(cn_event_name("奇袭者暗门"), None);
    }
}
