//! 计时采集：每个有名字的场景一个样本序列。
//!
//! 样本都保留下来，好让报告给出 数量 / 中位数 / p95 / 最大值。M1 一次跑几秒，所以这个
//! 向量的大小受运行长度限制，并且每个场景只分配一次。

use std::time::Instant;

pub struct Series {
    pub name: &'static str,
    pub samples_ms: Vec<f64>,
    started: Option<Instant>,
}

impl Series {
    pub fn new(name: &'static str, capacity: usize) -> Self {
        Self {
            name,
            samples_ms: Vec::with_capacity(capacity),
            started: None,
        }
    }

    pub fn start(&mut self) {
        self.started = Some(Instant::now());
    }

    /// 结束 `start` 打开的那段时间并记录下来。
    pub fn stop(&mut self) {
        if let Some(t) = self.started.take() {
            self.samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
    }

    pub fn stats(&self) -> Stats {
        if self.samples_ms.is_empty() {
            return Stats::default();
        }
        let mut sorted = self.samples_ms.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let n = sorted.len();
        let median = if n % 2 == 1 {
            sorted[n / 2]
        } else {
            (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
        };
        // 最近秩 p95：不低于 95% 样本的那个最小值。
        let rank = ((n as f64) * 0.95).ceil().max(1.0) as usize;
        let p95 = sorted[rank.min(n) - 1];
        Stats {
            count: n,
            median_ms: median,
            p95_ms: p95,
            max_ms: sorted[n - 1],
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub count: usize,
    pub median_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

pub fn print_table(rows: &[(&str, Stats)]) {
    println!(
        "{:<34} {:>7} {:>10} {:>10} {:>10}",
        "scenario", "count", "median ms", "p95 ms", "max ms"
    );
    for (name, s) in rows {
        println!(
            "{:<34} {:>7} {:>10.3} {:>10.3} {:>10.3}",
            name, s.count, s.median_ms, s.p95_ms, s.max_ms
        );
    }
}
