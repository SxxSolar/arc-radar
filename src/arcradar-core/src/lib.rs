//! ArcRadar 的纯屏幕识别引擎。
//!
//! 输入是截取的像素与离线数据包（公开地图数据与离线点位）。这里不打开游戏进程，
//! 不读它的内存，也不合成输入。

pub mod config;
pub mod data;
pub mod engine;
pub mod events;
pub mod frame;
pub mod gate;
pub mod geo;
pub mod kinds;
pub mod layout;
pub mod lock;
pub mod markers;
pub mod panels;
pub mod track;
pub mod zones;

/// 本 crate 的版本，取自 `Cargo.toml`。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
