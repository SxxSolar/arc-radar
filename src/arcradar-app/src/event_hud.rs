//! 活动排期与关注提醒的纯逻辑：后台提醒判定、关注集合操作、主状态条活动摘要与排期详情行数据。
//!
//! 独立桌面悬浮窗已移除：活动排期卡片由顶部工具栏下方的抽屉展示（`render` 负责绘制），
//! 本模块不创建窗口、不构建场景、不碰 Win32 消息循环。

use std::collections::{HashSet, VecDeque};

use arcradar_core::data::MAPS;
use arcradar_core::events::{self, Event, Schedule, Source};

/// 提醒去重集合的容量上限（进程内 FIFO 淘汰）。
const REMINDER_MEMORY: usize = 256;

/// 右下角紧凑活动排期卡片「即将开始」最多列出的条数。
pub const MAX_DRAWER_UPCOMING: usize = 2;
/// 右下角紧凑活动排期卡片「进行中」最多列出的条数。
pub const MAX_DRAWER_LIVE: usize = 2;

/// 托盘「关注事件」子菜单列出的可开关事件：`(规范名 Event.name, 事件显示名)`。
///
/// 「绝境女王」与「收割者」在 `cn_event` 后共享规范名 `"Harvester"`（共用位 2），
/// 所以关注目录里「绝境女王」使用独立存储 key `"Harvester@绝境女王"` 与普通收割者区分。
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

/// 一个排期 `Event` 唯一对应的关注 key（与菜单勾选、详情行点击、提醒匹配共用同一口径）。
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

/// 固定 8 字符 `HH:MM:SS` 倒计时（向上取整到秒；超 99 小时收敛到 99 小时以保证定宽不溢出）。
pub fn format_hms(ms: i64) -> String {
    let s = if ms <= 0 { 0 } else { ms.saturating_add(999) / 1000 };
    let hours = (s / 3600).min(99);
    format!("{:02}:{:02}:{:02}", hours, (s % 3600) / 60, s % 60)
}

/// `HH:MM`（本地时区，仅在展示开始时刻使用，不用于倒计时差值）。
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

/// 当前系统本地时区相对 UTC 的分钟偏移（只读系统时区）。
pub fn local_tz_offset_minutes() -> i64 {
    unsafe {
        let mut local = WinSystemTime::default();
        let mut utc = WinSystemTime::default();
        GetLocalTime(&mut local);
        GetSystemTime(&mut utc);
        (civil_ms(local) - civil_ms(utc)) / 60_000
    }
}

fn event_display_name(e: &Event) -> String {
    if e.manual {
        let label = event_label(&e.name, "");
        if label == e.name && !e.cn_name.is_empty() { e.cn_name.clone() } else { label }
    } else {
        // 非手工排期事件优先用回包自带的中文显示名：绝境女王与收割者共用 `name="Harvester"`。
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

/// 活动排期卡片一行活动的纯数据：名称、右侧文案（8 字符倒计时或「手工」）与关注状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityRow {
    /// 点击切换关注用的 key；空串表示不可点选。
    pub canonical: String,
    pub label: String,
    /// 8 字符 `HH:MM:SS` 或 `手工`。
    pub right: String,
    pub followed: bool,
    pub live: bool,
}

/// 活动排期卡片的完整纯数据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityCardData {
    /// 排期离线/未获取：卡片只画提示语，不画空分组。
    pub offline: bool,
    /// 右上角小标签：`本局`、`按排期` 或 `排期投票`。
    pub tag: &'static str,
    pub live: Vec<ActivityRow>,
    pub upcoming: Vec<ActivityRow>,
}

fn row_for(e: &Event, now_ms: i64, live: bool, followed: &[String]) -> ActivityRow {
    let right = if e.manual {
        "手工".to_string()
    } else if live {
        format_hms(e.end_ms.saturating_sub(now_ms))
    } else {
        format_hms(e.start_ms.saturating_sub(now_ms))
    };
    ActivityRow {
        canonical: event_follow_key(e).to_string(),
        label: event_display_name(e),
        right,
        followed: is_event_followed(followed, e),
        live,
    }
}

/// 构建右下角活动排期卡片的数据：分组「进行中」（最多 2 条）与「即将开始」（最多 2 条）。
/// 卡片默认在地图右侧原生图例下方常驻显示，按 F8 显示或隐藏。
pub fn activity_card_data(
    map: Option<&str>,
    seen_event: Option<(&str, &str, &[u8])>,
    schedule: Option<&Schedule>,
    now_ms: i64,
    followed: &[String],
) -> ActivityCardData {
    let offline = matches!(schedule.map(Schedule::state), None | Some(Source::Unavailable));
    let sched_state = schedule.map(Schedule::state);
    let seen_for_map = match (seen_event, map) {
        (Some((smap, cn, bits)), Some(m)) if smap == m => Some((cn, bits)),
        _ => None,
    };
    let tag = if offline {
        "排期离线"
    } else if seen_for_map.is_some() && sched_state == Some(Source::Schedule) {
        "本局"
    } else if sched_state == Some(Source::Voting) {
        "排期投票"
    } else {
        "按排期"
    };
    if offline {
        return ActivityCardData { offline: true, tag, live: Vec::new(), upcoming: Vec::new() };
    }
    let Some(s) = schedule else {
        return ActivityCardData { offline: true, tag, live: Vec::new(), upcoming: Vec::new() };
    };
    let mut live: Vec<ActivityRow> = Vec::new();
    let map_id = map.unwrap_or("");
    let active = s.active(map_id, now_ms);
    if let Some((_cn, bits)) = seen_for_map {
        // 本局图例点名的活动优先：与图例一致的场次列在前面，其余排期进行中的补齐。
        let table = events::event_bits(map_id);
        for &bit in bits {
            if live.len() >= MAX_DRAWER_LIVE {
                break;
            }
            let Some((canon, _)) = table.iter().find(|(_, b)| *b == bit) else { continue };
            if let Some(e) = active.iter().find(|e| &e.name == canon) {
                live.push(row_for(e, now_ms, true, followed));
            }
        }
    }
    for e in &active {
        if live.len() >= MAX_DRAWER_LIVE {
            break;
        }
        if !live.iter().any(|r| r.canonical == event_follow_key(e)) {
            live.push(row_for(e, now_ms, true, followed));
        }
    }

    let mut upcoming: Vec<ActivityRow> = Vec::new();
    let mut up_events = s.upcoming(map_id, now_ms);
    up_events.sort_by_key(|e| e.start_ms);
    for e in up_events.iter().take(MAX_DRAWER_UPCOMING) {
        upcoming.push(row_for(e, now_ms, false, followed));
    }
    // 本图即将开始不足 2 条时，补上全图轮换里最近的场次（名称带地图前缀，仍右对齐倒计时）。
    if upcoming.len() < MAX_DRAWER_UPCOMING {
        let mut all_up: Vec<Event> = Vec::new();
        for m in MAPS {
            for e in s.upcoming(m, now_ms) {
                if e.manual || e.start_ms == i64::MIN || e.start_ms == i64::MAX {
                    continue;
                }
                if !all_up.iter().any(|x: &Event| x.map == e.map && x.start_ms == e.start_ms) {
                    all_up.push(e.clone());
                }
            }
        }
        all_up.sort_by_key(|e| e.start_ms);
        for e in all_up {
            if upcoming.len() >= MAX_DRAWER_UPCOMING {
                break;
            }
            let prefix = map.filter(|m| **m != e.map).map(|_| ()).is_some() || map.is_none();
            let mut row = row_for(&e, now_ms, false, followed);
            if prefix {
                row.label = format!("{} · {}", map_zh_short(&e.map), row.label);
            }
            if !upcoming.iter().any(|r| r.canonical == row.canonical && r.right == row.right) {
                upcoming.push(row);
            }
        }
    }

    ActivityCardData { offline: false, tag, live, upcoming }
}

fn map_zh_short(map: &str) -> String {
    // 调用方拥有 manifest 地图中文名；这里只用排期常见的地图 id 做轻量兜底标签。
    match map {
        "dam" => "大坝".to_string(),
        "spaceport" => "太空港".to_string(),
        "buried-city" => "废城".to_string(),
        "blue-gate" => "蓝门".to_string(),
        "stella-montis" => "星辰山".to_string(),
        "riven-tides" => "裂潮镇".to_string(),
        _ => map.to_string(),
    }
}

/// 已提醒场次去重器：进程内按 `(map, key, start_ms)` 记录，FIFO 保留最近 256 个场次。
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
    fn hms_is_always_eight_characters_and_compact_switches_at_one_hour() {
        for ms in [0, -500, 1, 65_000, 3_600_000, 3_723_000, 27 * 60_000, 58 * 60_000 + 33_000, i64::MAX, i64::MIN] {
            let h = format_hms(ms);
            assert_eq!(h.len(), 8, "{ms} -> {h}");
            assert_eq!(h.as_bytes()[2], b':');
            assert_eq!(h.as_bytes()[5], b':');
        }
        assert_eq!(format_hms(3_723_000), "01:02:03");
        assert_eq!(format_hms(48 * 60_000 + 33_000), "00:48:33");
    }

    #[test]
    fn hhmm_format_is_stable() {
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

        assert!(tracker.due_reminders(Some(&s), now, &followed, 5, &map_zh, 480).is_empty());
        let t5 = start - 5 * 60_000;
        let notes = tracker.due_reminders(Some(&s), t5, &followed, 5, &map_zh, 480);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("收获季节"), "{notes:?}");
        assert!(notes[0].contains("大坝战场"), "{notes:?}");
        assert!(notes[0].contains("关注事件提醒"), "{notes:?}");
        assert!(tracker.due_reminders(Some(&s), t5 + 10_000, &followed, 5, &map_zh, 480).is_empty());
        assert!(tracker.due_reminders(Some(&s), t5 + 200_000, &followed, 5, &map_zh, 480).is_empty());

        let mut fresh = ReminderTracker::default();
        assert!(fresh.due_reminders(Some(&s), start, &followed, 5, &map_zh, 480).is_empty());
        assert!(fresh.due_reminders(Some(&s), start + 60_000, &followed, 5, &map_zh, 480).is_empty());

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

        // 卡片数据遇到 manual（i64::MIN/MAX）也不 panic、不显示负号倒计时。
        let card = activity_card_data(Some("dam"), None, Some(&s), now, &followed);
        assert!(card.live.iter().any(|r| r.right == "手工"));
        for row in card.live.iter().chain(card.upcoming.iter()) {
            if row.right != "手工" {
                assert_eq!(row.right.len(), 8, "{row:?}");
                assert!(!row.right.starts_with('-'));
            }
        }
    }

    #[test]
    fn unavailable_schedule_shows_offline_text_and_skips_reminders() {
        let s = Schedule::unavailable(0.0);
        assert_eq!(s.state(), Source::Unavailable);
        assert!(activity_card_data(Some("blue-gate"), None, None, 1000, &[]).offline);

        let card = activity_card_data(Some("blue-gate"), None, Some(&s), 1000, &["Lush Blooms".into()]);
        assert!(card.offline);
        assert!(card.live.is_empty() && card.upcoming.is_empty());
        let mut tracker = ReminderTracker::default();
        assert!(tracker.due_reminders(Some(&s), 0, &["Lush Blooms".into()], 5, &map_zh, 480).is_empty());
        assert!(tracker.due_reminders(None, 0, &["Lush Blooms".into()], 5, &map_zh, 480).is_empty());
    }

    #[test]
    fn card_rows_list_live_then_upcoming_in_order() {
        let now = 1_000_000i64;
        let s = Schedule {
            server_time_ms: now,
            vote_counting: false,
            ongoing: vec![
                ev("blue-gate", "Cold Snap", "寒潮", now - 60_000, now + 27 * 60_000, false),
                ev("blue-gate", "Harvester", "绝境女王", now - 60_000, now + 10 * 60_000, false),
            ],
            upcoming: vec![
                ev("blue-gate", "Landing ProbesFinalFight", "深度探测", now + 48 * 60_000 + 33_000, now + 90 * 60_000, false),
                ev("blue-gate", "Night Raid", "夜间奇袭", now + 55 * 60_000, now + 120 * 60_000, false),
            ],
            fetched: 0.0,
            reachable: true,
        };
        let card = activity_card_data(Some("blue-gate"), None, Some(&s), now, &[]);
        assert!(!card.offline);
        assert_eq!(card.live.len(), 2);
        assert_eq!(card.live[0].right.len(), 8);
        assert_eq!(card.upcoming[0].right, "00:48:33");
        assert_eq!(card.upcoming[1].right, "00:55:00");
    }

    #[test]
    fn activity_card_rows_align_and_carry_followed_star_and_hell_key() {
        let now = 1_000_000i64;
        let hell = ev("blue-gate", "Harvester", "绝境女王", now - 60_000, now + 600_000, false);
        let regular = ev("blue-gate", "Harvester", "收割者", now - 60_000, now + 900_000, false);
        let s = Schedule {
            server_time_ms: now,
            vote_counting: false,
            ongoing: vec![hell, regular],
            upcoming: vec![
                ev("blue-gate", "Cold Snap", "寒潮", now + 48 * 60_000 + 33_000, now + 108 * 60_000, false),
                ev("blue-gate", "Lush Blooms", "收获季节", now + 97 * 60_000 + 30_000, now + 157 * 60_000, false),
            ],
            fetched: 0.0,
            reachable: true,
        };
        let only_hell = vec![HARVESTER_HELL_KEY.to_string()];
        // 提前提醒针对「即将开始且进入提醒窗口」的场次：另造一份 2 分钟后开始的绝境女王与 3 分钟后开始的收割者排期。
        let remind_sched = Schedule {
            server_time_ms: now,
            vote_counting: false,
            ongoing: vec![],
            upcoming: vec![
                ev("blue-gate", "Harvester", "绝境女王", now + 2 * 60_000, now + 62 * 60_000, false),
                ev("blue-gate", "Harvester", "收割者", now + 3 * 60_000, now + 63 * 60_000, false),
            ],
            fetched: 0.0,
            reachable: true,
        };
        let mut t1 = ReminderTracker::default();
        let notes1 = t1.due_reminders(Some(&remind_sched), now, &only_hell, 5, &map_zh, 480);
        assert_eq!(notes1.len(), 1, "{notes1:?}");
        assert!(notes1[0].contains("绝境女王"));

        let card = activity_card_data(Some("blue-gate"), None, Some(&s), now, &only_hell);
        let labels: Vec<&str> = card.live.iter().map(|r| r.label.as_str()).collect();
        assert!(labels.contains(&"绝境女王"), "{labels:?}");
        assert!(labels.contains(&"收割者"), "{labels:?}");
        assert_eq!(card.live.iter().filter(|r| r.followed).count(), 1, "只有绝境女王带星");
        for r in card.live.iter().chain(card.upcoming.iter()) {
            assert_eq!(r.right.len(), 8, "{r:?}");
        }
        assert_eq!(card.upcoming[0].right, "00:48:33");
        assert_eq!(card.upcoming[1].right, "01:37:30");
    }

    #[test]
    fn every_follow_catalog_item_maps_bijectively_and_never_cross_triggers() {
        let now = 1_000_000i64;
        let mut keys = std::collections::HashSet::new();
        for (key, _) in FOLLOW_CATALOG {
            assert!(keys.insert(key), "FOLLOW_CATALOG 存在重复存储 key: {key}");
        }
        for (key, cn) in FOLLOW_CATALOG {
            let canonical_name = if key == HARVESTER_HELL_KEY { "Harvester" } else { key };
            let target = ev("dam", canonical_name, cn, now + 2 * 60_000, now + 62 * 60_000, false);
            assert_eq!(event_follow_key(&target), key, "目录项 {cn} ({key}) 的映射不双射");
            assert_eq!(event_display_name(&target), cn);

            let mut upcoming = vec![target.clone()];
            for (other_key, other_cn) in FOLLOW_CATALOG {
                if other_key != key {
                    let other_name = if other_key == HARVESTER_HELL_KEY { "Harvester" } else { other_key };
                    upcoming.push(ev("dam", other_name, other_cn, now + 3 * 60_000, now + 63 * 60_000, false));
                }
            }
            let s = Schedule { server_time_ms: now, vote_counting: false, ongoing: vec![], upcoming, fetched: 0.0, reachable: true };
            let followed = vec![key.to_string()];
            let mut tracker = ReminderTracker::default();
            let notes = tracker.due_reminders(Some(&s), now, &followed, 5, &map_zh, 480);
            assert_eq!(notes.len(), 1, "只勾「{cn}」时应恰好只提醒它自己，实际: {notes:?}");
            assert!(notes[0].contains(cn));
            assert!(is_event_followed(&followed, &target));
        }
    }
}
