//! 进程级文件日志：每条记录一行 UTC 时间，按天分文件，按大小轮转。
//!
//! 一条记录的格式是 `YYYY-MM-DDThh:mm:ss.mmmZ LEVEL message`。活动文件始终是
//! `arcradar-YYYYMMDD.log`；当下一条记录会让它超过 [`MAX_BYTES`] 时，它被改名为
//! `arcradar-YYYYMMDD-N.log` 并新开一个文件，而且只保留最新的 [`KEEP_FILES`] 个
//! `arcradar-*.log` 文件。这里没有任何代码会 panic：写不进文件的那一行改走 stderr，
//! 下一行再重试写文件。

use std::fmt::{self, Write as _};
use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// 一条记录会让活动文件超过这个大小时就轮转。
const MAX_BYTES: u64 = 2 * 1024 * 1024;
/// 日志目录里保留多少个 `arcradar-*.log` 文件，活动文件也计入在内。
const KEEP_FILES: usize = 5;
const PREFIX: &str = "arcradar-";
const SUFFIX: &str = ".log";
const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
        }
    }
}

struct State {
    level: Level,
    dir: Option<PathBuf>,
    file: Option<File>,
    path: Option<PathBuf>,
    /// 已打开文件的公历日期；来自另一个日期的记录会打开那天的文件。
    date: (i64, u32, u32),
    written: u64,
    /// 复用的记录缓冲区，所以稳定输出的日志在第一行之后不再分配内存。
    line: String,
}

static STATE: Mutex<State> = Mutex::new(State {
    level: Level::Info,
    dir: None,
    file: None,
    path: None,
    date: (0, 0, 0),
    written: 0,
    line: String::new(),
});

fn lock() -> MutexGuard<'static, State> {
    // 持锁期间 panic 最多留下一行写了一半的记录；状态本身仍然可用，所以互斥量中毒不是
    // 停止记日志的理由。
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 自 Unix 纪元以来的毫秒数；系统时钟早于纪元时为 0。
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis().min(i64::MAX as u128) as i64)
}

/// 把自 1970-01-01 以来的天数换算成外推格里高利历的 `(year, month, day)`。
///
/// 纪元被挪到 0000-03-01，这样闰日就是 400 年周期的最后一天，年长规律就成了一条除法链。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_shifted = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_shifted + 2) / 5 + 1) as u32;
    let month = if month_shifted < 10 {
        month_shifted + 3
    } else {
        month_shifted - 9
    } as u32;
    (
        year_of_era as i64 + era * 400 + i64::from(month <= 2),
        month,
        day,
    )
}

fn push_number(out: &mut String, mut value: u64, width: usize) {
    let mut digits = [0u8; 20];
    let mut len = 0;
    loop {
        digits[len] = b'0' + (value % 10) as u8;
        value /= 10;
        len += 1;
        if value == 0 {
            break;
        }
    }
    for _ in len..width {
        out.push('0');
    }
    for &digit in digits[..len].iter().rev() {
        out.push(digit as char);
    }
}

/// 为自 Unix 纪元以来的 `ms` 毫秒追加 `YYYY-MM-DDThh:mm:ss.mmmZ`。
fn push_timestamp(out: &mut String, ms: i64) {
    let (year, month, day) = civil_from_days(ms.div_euclid(DAY_MS));
    let time = ms.rem_euclid(DAY_MS);
    push_number(out, year as u64, 4);
    out.push('-');
    push_number(out, u64::from(month), 2);
    out.push('-');
    push_number(out, u64::from(day), 2);
    out.push('T');
    push_number(out, (time / 3_600_000) as u64, 2);
    out.push(':');
    push_number(out, (time / 60_000 % 60) as u64, 2);
    out.push(':');
    push_number(out, (time / 1000 % 60) as u64, 2);
    out.push('.');
    push_number(out, (time % 1000) as u64, 3);
    out.push('Z');
}

#[cfg(test)]
fn timestamp(ms: i64) -> String {
    let mut out = String::new();
    push_timestamp(&mut out, ms);
    out
}

/// 让一条记录保持在一行内：跨行的消息否则会产生没有时间戳的续行，`tail` 会返回半条记录。
struct OneLine<'a>(&'a mut String);

impl fmt::Write for OneLine<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let mut parts = text.split(['\n', '\r']).filter(|part| !part.is_empty());
        if let Some(first) = parts.next() {
            self.0.push_str(first);
        }
        for part in parts {
            self.0.push(' ');
            self.0.push_str(part);
        }
        Ok(())
    }
}

fn is_log_name(name: &str) -> bool {
    name.starts_with(PREFIX) && name.ends_with(SUFFIX)
}

/// `dir` 里的日志文件，最新的在前（时间相同按文件名排序，所以顺序是稳定的）。
fn log_files(dir: &Path) -> Vec<(SystemTime, String, PathBuf)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(SystemTime, String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            if !is_log_name(&name) {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().unwrap_or(UNIX_EPOCH);
            Some((modified, name, entry.path()))
        })
        .collect();
    files.sort_by(|a, b| (&b.0, &b.1).cmp(&(&a.0, &a.1)));
    files
}

fn file_stem(date: (i64, u32, u32)) -> String {
    format!("{PREFIX}{:04}{:02}{:02}", date.0, date.1, date.2)
}

impl State {
    /// 以追加模式打开（或创建）`dir/arcradar-YYYYMMDD.log`。
    fn open(&mut self, date: (i64, u32, u32)) -> bool {
        let Some(dir) = self.dir.as_ref() else {
            return false;
        };
        let path = dir.join(format!("{}{SUFFIX}", file_stem(date)));
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(file) => {
                self.written = file.metadata().map_or(0, |meta| meta.len());
                self.file = Some(file);
                self.path = Some(path);
                self.date = date;
                self.prune();
                true
            }
            Err(_) => false,
        }
    }

    /// 把写满的活动文件挪到一边，并用同一个名字新开一个。
    ///
    /// 文件改名或重新打开失败时返回 `false`；调用方随后继续追加，所以文件被别的进程锁住
    /// 只会推迟轮转。
    fn rotate(&mut self) -> bool {
        let (Some(dir), Some(path)) = (self.dir.clone(), self.path.clone()) else {
            return false;
        };
        self.file = None; // Windows 不能改名一个还开着的文件。
        let stem = file_stem(self.date);
        for index in 1..u32::MAX {
            let target = dir.join(format!("{stem}-{index}{SUFFIX}"));
            if !target.exists() {
                if fs::rename(&path, &target).is_err() {
                    return false;
                }
                self.written = 0;
                break;
            }
        }
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(file) => {
                self.file = Some(file);
                self.prune();
                true
            }
            Err(_) => false,
        }
    }

    fn prune(&self) {
        let Some(dir) = self.dir.as_ref() else {
            return;
        };
        for (_, _, path) in log_files(dir).into_iter().skip(KEEP_FILES) {
            if self.path.as_ref() != Some(&path) {
                let _ = fs::remove_file(path);
            }
        }
    }

    fn emit(&mut self, ms: i64) {
        let date = civil_from_days(ms.div_euclid(DAY_MS));
        if self.dir.is_none() {
            eprint!("{}", self.line);
            return;
        }
        if self.file.is_none() || date != self.date {
            if !self.open(date) {
                eprint!("{}", self.line);
                return;
            }
        } else if self.written + self.line.len() as u64 > MAX_BYTES && !self.rotate() && !self.open(date)
        {
            eprint!("{}", self.line);
            return;
        }
        let wrote = match self.file.as_mut() {
            Some(file) => file.write_all(self.line.as_bytes()).and_then(|_| file.flush()),
            None => Err(std::io::Error::other("log file not open")),
        };
        match wrote {
            Ok(()) => self.written += self.line.len() as u64,
            Err(_) => {
                self.file = None;
                self.path = None;
                eprint!("{}", self.line);
            }
        }
    }

    /// 写一条不受当前级别过滤限制的记录并立即落盘：启动横幅在任何日志级别下都要写，
    /// 否则日志文件从创建起就是 0 字节。
    fn emit_unfiltered(&mut self, level: Level, args: fmt::Arguments<'_>) {
        let ms = now_ms();
        self.line.clear();
        push_timestamp(&mut self.line, ms);
        self.line.push(' ');
        self.line.push_str(level.tag());
        self.line.push(' ');
        let _ = write!(OneLine(&mut self.line), "{args}");
        self.line.push('\n');
        self.emit(ms);
    }
}

/// 日志文件的最后 `max_lines` 行，旧的在前，不带结尾的换行。
///
/// 分块从后往前读，所以从一个满文件里取一小段尾巴只花几 KB，而不是读整个文件。
fn tail_file(path: &Path, max_lines: usize) -> String {
    const CHUNK: u64 = 8192;
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let Ok(len) = file.metadata().map(|meta| meta.len()) else {
        return String::new();
    };
    let mut pos = len;
    let mut bytes: Vec<u8> = Vec::new();
    let mut newlines = 0;
    // 比要求多一个换行，意味着下面第一段一定是不完整的。
    while pos > 0 && newlines <= max_lines {
        let count = pos.min(CHUNK) as usize;
        pos -= count as u64;
        let start = bytes.len();
        bytes.resize(start + count, 0);
        if file.seek(SeekFrom::Start(pos)).is_err() || file.read_exact(&mut bytes[start..]).is_err() {
            return String::new();
        }
        newlines = bytes.iter().filter(|&&byte| byte == b'\n').count();
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.rsplit('\n').collect();
    if lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0); // 结束最后一条记录的那个换行
    }
    if pos > 0 && !lines.is_empty() {
        lines.remove(0); // 一条更旧记录被截断的头部
    }
    lines.truncate(max_lines);
    lines.reverse();
    lines.join("\n")
}

/// 从现在起按哪个级别过滤记录。已打开的文件保持不变。
pub fn set_level(level: Level) {
    lock().level = level;
}

/// 把日志指向 `dir`（不存在就创建）并打开今天的文件。永不失败。
pub fn init(dir: &Path, level: Level) {
    let mut state = lock();
    state.level = level;
    state.dir = Some(dir.to_path_buf());
    state.file = None;
    state.path = None;
    let _ = fs::create_dir_all(dir);
    state.open(civil_from_days(now_ms().div_euclid(DAY_MS)));
    let data_dir = std::env::var("ARCRADAR_DATA_DIR").unwrap_or_else(|_| "default".to_string());
    state.emit_unfiltered(
        Level::Info,
        format_args!(
            "日志启动 version={} pid={} 日志目录={} 数据目录={}",
            env!("CARGO_PKG_VERSION"),
            std::process::id(),
            dir.display(),
            data_dir
        ),
    );
}

/// 写一条记录。低于当前级别的记录在格式化任何东西之前就被丢弃。
pub fn log(level: Level, args: fmt::Arguments<'_>) {
    let mut state = lock();
    if level > state.level {
        return;
    }
    let ms = now_ms();
    state.line.clear();
    push_timestamp(&mut state.line, ms);
    state.line.push(' ');
    state.line.push_str(level.tag());
    state.line.push(' ');
    let _ = write!(OneLine(&mut state.line), "{args}");
    state.line.push('\n');
    state.emit(ms);
}

/// 活动的日志文件；没有打开文件时为 `None`。
pub fn current_path() -> Option<PathBuf> {
    lock().path.clone()
}

/// 活动文件的最后 `max_lines` 条记录；没有打开文件时取最新日志文件的。
pub fn tail(max_lines: usize) -> String {
    if max_lines == 0 {
        return String::new();
    }
    let path = {
        let state = lock();
        match (&state.path, &state.dir) {
            (Some(path), _) => Some(path.clone()),
            (None, Some(dir)) => log_files(dir).first().map(|(_, _, path)| path.clone()),
            (None, None) => None,
        }
    };
    path.map_or(String::new(), |path| tail_file(&path, max_lines))
}

#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => { $crate::log::log($crate::log::Level::Info, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! warn {
    ($($arg:tt)*) => { $crate::log::log($crate::log::Level::Warn, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => { $crate::log::log($crate::log::Level::Error, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => { $crate::log::log($crate::log::Level::Debug, format_args!($($arg)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_is_utc_with_milliseconds() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(timestamp(1_709_251_199_999), "2024-02-29T23:59:59.999Z");
        assert_eq!(timestamp(951_782_399_000), "2000-02-28T23:59:59.000Z");
        assert_eq!(timestamp(946_684_799_999), "1999-12-31T23:59:59.999Z");
        assert_eq!(timestamp(1_796_928_904_627), "2026-12-10T18:55:04.627Z");
        assert_eq!(timestamp(4_102_444_800_000), "2100-01-01T00:00:00.000Z");
    }

    #[test]
    fn a_record_stays_on_one_line() {
        let mut out = String::new();
        write!(OneLine(&mut out), "a{}b\r\nc", 1).unwrap();
        assert_eq!(out, "a1b c");
    }

    #[test]
    fn init_writes_startup_and_flushes_each_record_without_drop() {
        let base = std::env::temp_dir().join(format!(
            "arcradar-log-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let dir1 = base.join("a");
        let dir2 = base.join("b");
        // 单个测试串行做完两次 init，避免与其它使用全局 STATE 的测试并发交错。
        init(&dir1, Level::Warn);
        let path1 = current_path().expect("active log path");
        let len_after_init = fs::metadata(&path1).map(|m| m.len()).unwrap_or(0);
        assert!(len_after_init > 0, "startup line must hit disk immediately");

        // level=Warn 下 Info 被过滤，Warn 立即落盘且不 drop State。
        log(Level::Info, format_args!("should be filtered out"));
        log(Level::Warn, format_args!("warn persisted before drop {}", 7));
        let text1 = fs::read_to_string(&path1).expect("read active log");
        assert!(text1.contains("日志启动"), "{text1}");
        assert!(text1.contains("warn persisted before drop 7"), "{text1}");
        assert!(!text1.contains("should be filtered out"), "{text1}");

        // 再次 init 同一目录（模拟另一个实例或重启打开同一文件）：不清空已有内容。
        init(&dir1, Level::Info);
        log(Level::Info, format_args!("second open info record"));
        let text1_again = fs::read_to_string(&path1).expect("read reopened log");
        assert!(text1_again.contains("warn persisted before drop 7"), "{text1_again}");
        assert!(text1_again.contains("second open info record"), "{text1_again}");

        // 切换目录不影响落盘；Info 记录在不 drop State 的情况下立即写进新文件。
        init(&dir2, Level::Info);
        let path2 = current_path().expect("active log path 2");
        assert!(path2.starts_with(&dir2));
        log(Level::Info, format_args!("info persisted immediately in dir2"));
        log(Level::Debug, format_args!("filtered debug"));
        let text2_live = fs::read_to_string(&path2).expect("read new active log without drop");
        assert!(text2_live.contains("info persisted immediately in dir2"), "{text2_live}");
        let text2 = fs::read_to_string(&path2).unwrap();
        assert!(text2.contains("日志启动"));
        assert!(!text2.contains("filtered debug"));

        let _ = fs::remove_dir_all(&base);
    }
}
