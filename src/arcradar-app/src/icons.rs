//! 资源图标：每种标记种类的字形。
//!
//! 字形就是 `assets/icons/` 里的 SVG 文件：game-icons.net（CC BY 3.0；有两位作者以 CC0
//! 发布），以及本项目自己画的少数几个。它们被内嵌进来，好让可执行文件保持单文件。
//!
//! 由 `tools/vendor_icons.py` 生成。要改某个字形，就改那个脚本里的 种类 → 图标 表再运行
//! 它；不要手工改下面这些表。

use std::collections::HashMap;
use std::sync::OnceLock;

/// 每个图标文件开头那条铺满整个方形的背景路径；它不会被画出来。
#[cfg(test)]
const BACKGROUND_PATH: &str = "<path d=\"M0 0h512v512H0z\"/>";
/// 白色字形路径从哪里开始，一直到它的 `d` 的开引号为止（含）。
const GLYPH_PATH: &str = "<path fill=\"#fff\" d=\"";

/// 一个字形。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Icon {
    /// 作者与名称，与 `assets/icons/` 里和署名文件里的一致。
    pub name: &'static str,
    /// 这个图标的 SVG 文件。
    pub svg: &'static str,
}

/// 全部字形，自己画的排在最后。
pub const ICONS: [Icon; 83] = [
    Icon { name: "caro-asercion/fridge", svg: include_str!("../assets/icons/caro-asercion__fridge.svg") },
    Icon { name: "caro-asercion/grand-piano", svg: include_str!("../assets/icons/caro-asercion__grand-piano.svg") },
    Icon { name: "caro-asercion/subway-train", svg: include_str!("../assets/icons/caro-asercion__subway-train.svg") },
    Icon { name: "delapouite/agave", svg: include_str!("../assets/icons/delapouite__agave.svg") },
    Icon { name: "delapouite/all-seeing-eye", svg: include_str!("../assets/icons/delapouite__all-seeing-eye.svg") },
    Icon { name: "delapouite/backpack", svg: include_str!("../assets/icons/delapouite__backpack.svg") },
    Icon { name: "delapouite/barrel", svg: include_str!("../assets/icons/delapouite__barrel.svg") },
    Icon { name: "delapouite/basket", svg: include_str!("../assets/icons/delapouite__basket.svg") },
    Icon { name: "delapouite/broken-wall", svg: include_str!("../assets/icons/delapouite__broken-wall.svg") },
    Icon { name: "delapouite/button-finger", svg: include_str!("../assets/icons/delapouite__button-finger.svg") },
    Icon { name: "delapouite/cactus", svg: include_str!("../assets/icons/delapouite__cactus.svg") },
    Icon { name: "delapouite/cardboard-box", svg: include_str!("../assets/icons/delapouite__cardboard-box.svg") },
    Icon { name: "delapouite/cargo-crate", svg: include_str!("../assets/icons/delapouite__cargo-crate.svg") },
    Icon { name: "delapouite/cargo-ship", svg: include_str!("../assets/icons/delapouite__cargo-ship.svg") },
    Icon { name: "delapouite/cctv-camera", svg: include_str!("../assets/icons/delapouite__cctv-camera.svg") },
    Icon { name: "delapouite/chainsaw", svg: include_str!("../assets/icons/delapouite__chainsaw.svg") },
    Icon { name: "delapouite/cherry", svg: include_str!("../assets/icons/delapouite__cherry.svg") },
    Icon { name: "delapouite/city-car", svg: include_str!("../assets/icons/delapouite__city-car.svg") },
    Icon { name: "delapouite/corner-flag", svg: include_str!("../assets/icons/delapouite__corner-flag.svg") },
    Icon { name: "delapouite/delivery-drone", svg: include_str!("../assets/icons/delapouite__delivery-drone.svg") },
    Icon { name: "delapouite/elevator", svg: include_str!("../assets/icons/delapouite__elevator.svg") },
    Icon { name: "delapouite/exit-door", svg: include_str!("../assets/icons/delapouite__exit-door.svg") },
    Icon { name: "delapouite/eye-target", svg: include_str!("../assets/icons/delapouite__eye-target.svg") },
    Icon { name: "delapouite/fallout-shelter", svg: include_str!("../assets/icons/delapouite__fallout-shelter.svg") },
    Icon { name: "delapouite/farm-tractor", svg: include_str!("../assets/icons/delapouite__farm-tractor.svg") },
    Icon { name: "delapouite/fern", svg: include_str!("../assets/icons/delapouite__fern.svg") },
    Icon { name: "delapouite/fertilizer-bag", svg: include_str!("../assets/icons/delapouite__fertilizer-bag.svg") },
    Icon { name: "delapouite/first-aid-kit", svg: include_str!("../assets/icons/delapouite__first-aid-kit.svg") },
    Icon { name: "delapouite/floor-hatch", svg: include_str!("../assets/icons/delapouite__floor-hatch.svg") },
    Icon { name: "delapouite/flower-star", svg: include_str!("../assets/icons/delapouite__flower-star.svg") },
    Icon { name: "delapouite/golem-head", svg: include_str!("../assets/icons/delapouite__golem-head.svg") },
    Icon { name: "delapouite/laptop", svg: include_str!("../assets/icons/delapouite__laptop.svg") },
    Icon { name: "delapouite/lemon", svg: include_str!("../assets/icons/delapouite__lemon.svg") },
    Icon { name: "delapouite/lockers", svg: include_str!("../assets/icons/delapouite__lockers.svg") },
    Icon { name: "delapouite/megaphone", svg: include_str!("../assets/icons/delapouite__megaphone.svg") },
    Icon { name: "delapouite/metal-golem-head", svg: include_str!("../assets/icons/delapouite__metal-golem-head.svg") },
    Icon { name: "delapouite/nest-birds", svg: include_str!("../assets/icons/delapouite__nest-birds.svg") },
    Icon { name: "delapouite/olive", svg: include_str!("../assets/icons/delapouite__olive.svg") },
    Icon { name: "delapouite/peach", svg: include_str!("../assets/icons/delapouite__peach.svg") },
    Icon { name: "delapouite/phone", svg: include_str!("../assets/icons/delapouite__phone.svg") },
    Icon { name: "delapouite/plant-roots", svg: include_str!("../assets/icons/delapouite__plant-roots.svg") },
    Icon { name: "delapouite/position-marker", svg: include_str!("../assets/icons/delapouite__position-marker.svg") },
    Icon { name: "delapouite/pulley-hook", svg: include_str!("../assets/icons/delapouite__pulley-hook.svg") },
    Icon { name: "delapouite/puzzle", svg: include_str!("../assets/icons/delapouite__puzzle.svg") },
    Icon { name: "delapouite/radio-tower", svg: include_str!("../assets/icons/delapouite__radio-tower.svg") },
    Icon { name: "delapouite/ropeway", svg: include_str!("../assets/icons/delapouite__ropeway.svg") },
    Icon { name: "delapouite/sailboat", svg: include_str!("../assets/icons/delapouite__sailboat.svg") },
    Icon { name: "delapouite/strongbox", svg: include_str!("../assets/icons/delapouite__strongbox.svg") },
    Icon { name: "delapouite/subway", svg: include_str!("../assets/icons/delapouite__subway.svg") },
    Icon { name: "delapouite/suitcase", svg: include_str!("../assets/icons/delapouite__suitcase.svg") },
    Icon { name: "delapouite/warehouse", svg: include_str!("../assets/icons/delapouite__warehouse.svg") },
    Icon { name: "delapouite/wooden-crate", svg: include_str!("../assets/icons/delapouite__wooden-crate.svg") },
    Icon { name: "lorc/aerial-signal", svg: include_str!("../assets/icons/lorc__aerial-signal.svg") },
    Icon { name: "lorc/anchor", svg: include_str!("../assets/icons/lorc__anchor.svg") },
    Icon { name: "lorc/android-mask", svg: include_str!("../assets/icons/lorc__android-mask.svg") },
    Icon { name: "lorc/bee", svg: include_str!("../assets/icons/lorc__bee.svg") },
    Icon { name: "lorc/campfire", svg: include_str!("../assets/icons/lorc__campfire.svg") },
    Icon { name: "lorc/compass", svg: include_str!("../assets/icons/lorc__compass.svg") },
    Icon { name: "lorc/frozen-block", svg: include_str!("../assets/icons/lorc__frozen-block.svg") },
    Icon { name: "lorc/grenade", svg: include_str!("../assets/icons/lorc__grenade.svg") },
    Icon { name: "lorc/incoming-rocket", svg: include_str!("../assets/icons/lorc__incoming-rocket.svg") },
    Icon { name: "lorc/key", svg: include_str!("../assets/icons/lorc__key.svg") },
    Icon { name: "lorc/knapsack", svg: include_str!("../assets/icons/lorc__knapsack.svg") },
    Icon { name: "lorc/land-mine", svg: include_str!("../assets/icons/lorc__land-mine.svg") },
    Icon { name: "lorc/mushroom", svg: include_str!("../assets/icons/lorc__mushroom.svg") },
    Icon { name: "lorc/padlock", svg: include_str!("../assets/icons/lorc__padlock.svg") },
    Icon { name: "lorc/parachute", svg: include_str!("../assets/icons/lorc__parachute.svg") },
    Icon { name: "lorc/radar-dish", svg: include_str!("../assets/icons/lorc__radar-dish.svg") },
    Icon { name: "lorc/rocket", svg: include_str!("../assets/icons/lorc__rocket.svg") },
    Icon { name: "lorc/snowflake-1", svg: include_str!("../assets/icons/lorc__snowflake-1.svg") },
    Icon { name: "lorc/snowman", svg: include_str!("../assets/icons/lorc__snowman.svg") },
    Icon { name: "lorc/spade", svg: include_str!("../assets/icons/lorc__spade.svg") },
    Icon { name: "lorc/sprout", svg: include_str!("../assets/icons/lorc__sprout.svg") },
    Icon { name: "lorc/tornado", svg: include_str!("../assets/icons/lorc__tornado.svg") },
    Icon { name: "priorblue/battery-100", svg: include_str!("../assets/icons/priorblue__battery-100.svg") },
    Icon { name: "quoting/bunker", svg: include_str!("../assets/icons/quoting__bunker.svg") },
    Icon { name: "sbed/ammo-box", svg: include_str!("../assets/icons/sbed__ammo-box.svg") },
    Icon { name: "sbed/electric", svg: include_str!("../assets/icons/sbed__electric.svg") },
    Icon { name: "sbed/rifle", svg: include_str!("../assets/icons/sbed__rifle.svg") },
    Icon { name: "sbed/shield", svg: include_str!("../assets/icons/sbed__shield.svg") },
    Icon { name: "skoll/siren", svg: include_str!("../assets/icons/skoll__siren.svg") },
    Icon { name: "skoll/trench-spade", svg: include_str!("../assets/icons/skoll__trench-spade.svg") },
    Icon { name: "self/drawers", svg: include_str!("../assets/icons/self__drawers.svg") },
];

/// 内置种类表里每个种类的字形，按 `(category, subcategory)` 索引。
const KIND_ICONS: [(&str, &str, u16); 83] = [
    ("containers", "ammo_crate", 76),
    ("containers", "android", 54),
    ("containers", "arc_courier", 19),
    ("containers", "arc_husk", 35),
    ("containers", "arc_probe", 67),
    ("containers", "bag", 5),
    ("containers", "baron_husk", 30),
    ("containers", "base_container", 12),
    ("containers", "basket", 7),
    ("containers", "box", 11),
    ("containers", "breachable_container", 51),
    ("containers", "car", 17),
    ("containers", "combat_supplies", 79),
    ("containers", "computer", 31),
    ("containers", "deforester_husk", 15),
    ("containers", "drawers_cabinets", 82),
    ("containers", "electrical_container", 77),
    ("containers", "frozen_raider_cache", 69),
    ("containers", "hurricane_cache", 73),
    ("containers", "industrial_container", 6),
    ("containers", "kitchen_cabinet", 0),
    ("containers", "locker", 33),
    ("containers", "med_crate", 27),
    ("containers", "raider_cache", 62),
    ("containers", "rocketeer_husk", 68),
    ("containers", "security_breach", 47),
    ("containers", "suitcase", 49),
    ("containers", "utility_crate", 59),
    ("containers", "wasp_husk", 55),
    ("containers", "weapon_case", 78),
    ("events", "antenna", 44),
    ("events", "assessor", 22),
    ("events", "bird", 36),
    ("events", "bunker", 75),
    ("events", "calibrated_transmitter", 52),
    ("events", "car_alarm", 80),
    ("events", "carrier_hatch", 53),
    ("events", "dig_spot", 71),
    ("events", "drop_in_loot", 66),
    ("events", "emperor_payload", 60),
    ("events", "flash_freeze", 58),
    ("events", "frigate_cargo", 13),
    ("events", "harvester", 24),
    ("events", "locked_gate_key", 61),
    ("events", "mine", 63),
    ("events", "piano", 1),
    ("events", "puzzle_button", 43),
    ("events", "security_camera", 14),
    ("events", "ship_model", 46),
    ("events", "snow_dig_spot", 81),
    ("events", "snow_pile", 70),
    ("events", "snowblind_dig_spot", 4),
    ("events", "snowblind_snow_pile", 69),
    ("locations", "antenna", 44),
    ("locations", "breach_room", 8),
    ("locations", "button", 9),
    ("locations", "emergency_shelter", 23),
    ("locations", "extraction", 21),
    ("locations", "field_crate", 11),
    ("locations", "field_depot", 50),
    ("locations", "fuel-cell", 74),
    ("locations", "gondola_landing", 45),
    ("locations", "hatch", 28),
    ("locations", "locked_room", 65),
    ("locations", "mast_lift", 20),
    ("locations", "metro_entrance", 48),
    ("locations", "metro_station", 2),
    ("locations", "mountaineers_detector", 57),
    ("locations", "player_spawn", 18),
    ("locations", "raider_camp", 56),
    ("locations", "supply_station", 39),
    ("locations", "zipline", 42),
    ("nature", "agave", 3),
    ("nature", "apricot", 38),
    ("nature", "candleberries", 16),
    ("nature", "fertilizer", 26),
    ("nature", "great-mullein", 29),
    ("nature", "lemons", 32),
    ("nature", "moss", 25),
    ("nature", "mushroom", 64),
    ("nature", "olive", 37),
    ("nature", "prickly-pear", 10),
    ("nature", "roots", 40),
];

/// 一个分类的字形：用于工具栏的分类胶囊，也用于数据包新增的、本构建不认识的种类。
const CATEGORY_ICONS: [(&str, u16); 4] = [
    ("containers", 11),
    ("events", 34),
    ("locations", 41),
    ("nature", 72),
];

/// 一个种类的字形，按种类表的 `(category, subcategory)` 查找。
pub fn for_kind(category: &str, subcategory: &str) -> u16 {
    static MAP: OnceLock<HashMap<(&'static str, &'static str), u16>> = OnceLock::new();
    let map = MAP.get_or_init(|| KIND_ICONS.iter().map(|&(c, s, i)| ((c, s), i)).collect());
    map.get(&(category, subcategory)).copied().unwrap_or_else(|| for_category(category))
}

/// 一个分类的字形。
pub fn for_category(category: &str) -> u16 {
    CATEGORY_ICONS
        .iter()
        .find(|(c, _)| *c == category)
        .map(|(_, i)| *i)
        .unwrap_or(0)
}

/// 图标文件里字形的路径数据：白色路径的 `d` 的开引号之后的内容。
pub fn glyph_path(svg: &str) -> Option<&str> {
    let start = svg.find(GLYPH_PATH)? + GLYPH_PATH.len();
    let end = start + svg[start..].find('"')?;
    let d = &svg[start..end];
    (!d.is_empty() && !d.contains("M0 0h512v512H0z")).then_some(d)
}

/// 一个图标字形单独放在 512 单位方形上的 SVG，不含图标文件里画的背景：路径以 `fill`
/// （`#rrggbb`）、`opacity` 填充，给了 `outline`（颜色、以用户单位计的宽度）时再叠一层描边。
pub fn glyph_svg(icon: u16, fill: &str, opacity: f32, outline: Option<(&str, f32)>) -> Option<String> {
    let d = glyph_path(ICONS.get(icon as usize)?.svg)?;
    let stroke = outline.map_or(String::new(), |(color, width)| {
        format!(
            "<path fill=\"none\" stroke=\"{color}\" stroke-width=\"{width:.1}\" stroke-opacity=\"0.600\" stroke-linejoin=\"round\" d=\"{d}\"/>"
        )
    });
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 512 512\">{stroke}<path fill=\"{fill}\" fill-opacity=\"{opacity:.3}\" d=\"{d}\"/></svg>"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_is_a_background_and_one_glyph_path_on_a_512_square() {
        for (i, icon) in ICONS.iter().enumerate() {
            assert_eq!(icon.svg.matches(BACKGROUND_PATH).count(), 1, "{} has no background path", icon.name);
            assert_eq!(icon.svg.matches(GLYPH_PATH).count(), 1, "{} has no white glyph path", icon.name);
            assert!(icon.svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 512 512\">"), "{}", icon.name);
            let d = glyph_path(icon.svg).unwrap_or_else(|| panic!("{} has no glyph path", icon.name));
            // 路径以一次移动开头，绝对（`M`）或相对（`m`）都可以。
            assert!(d.starts_with(['M', 'm']), "{}: {d}", icon.name);
            let svg = glyph_svg(i as u16, "#ffffff", 0.95, None).expect("glyph");
            let outlined = glyph_svg(i as u16, "#ffffff", 0.95, Some(("#000000", 46.0))).expect("glyph");
            assert!(outlined.contains("stroke=\"#000000\"") && outlined.contains("stroke-width=\"46.0\""), "{outlined}");
            assert_eq!(outlined.matches("<path").count(), 2);
            assert_eq!(svg.matches("<path").count(), 1);
            assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>") && svg.contains("fill=\"#ffffff\""), "{svg}");
            assert!(svg.contains("fill-opacity=\"0.950\""), "{svg}");
            assert!(!svg.contains("M0 0h512v512H0z"));
        }
    }

    #[test]
    fn every_kind_has_its_own_glyph_and_a_new_kind_falls_back_to_its_category() {
        let table = arcradar_core::kinds::KindTable::builtin();
        let mut seen = HashMap::new();
        for id in 0..table.len() as u16 {
            let kind = table.get(id).expect("kind");
            let icon = for_kind(&kind.category, &kind.subcategory);
            assert!((icon as usize) < ICONS.len(), "{} -> {icon}", kind.subcategory);
            assert!(seen.insert((kind.category.clone(), kind.subcategory.clone()), icon).is_none());
        }
        assert_eq!(seen.len(), KIND_ICONS.len(), "the table names a kind the kind table does not have");
        // 本构建不认识的种类仍然有字形，不认识的分类也一样。
        for category in ["containers", "locations", "nature", "events", "quests"] {
            assert!((for_kind(category, "not_a_kind") as usize) < ICONS.len());
        }
        for (_, icon) in CATEGORY_ICONS {
            assert!((icon as usize) < ICONS.len());
        }
    }

    #[test]
    fn a_file_without_the_glyph_path_has_no_glyph() {
        assert_eq!(glyph_path("<svg></svg>"), None);
        assert_eq!(glyph_path("<path fill=\"#fff\" d=\"\"/>"), None);
        assert_eq!(glyph_path("<path fill=\"#fff\" d=\"M0 0h512v512H0z\"/>"), None);
        assert_eq!(glyph_svg(ICONS.len() as u16, "#ffffff", 1.0, None), None);
    }
}
