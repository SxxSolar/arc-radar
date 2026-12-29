#!/usr/bin/env python3
"""把 game-icons.net 的点位图标收进应用，并生成署名文件。

    python tools/vendor_icons.py            # 在仓库根目录运行

`data/kinds.json`（即 `docs/KINDS.md` 的种类表）里的每一种，下表都指定了
game-icons.net 的一个图标。每个图标都从固定的提交原样保存为
`src/arcradar-app/assets/icons/<author>__<slug>.svg`，这样仓库里的文件可以与上游逐一核对。
已存在的文件不会重复下载。脚本据此写出

    src/arcradar-app/src/icons.rs                 种类 → 字形表、内嵌 SVG、测试
    src/arcradar-app/assets/icons/CREDITS.txt     作者、每个图标的来源、许可
    src/arcradar-app/assets/icons/LICENSE-game-icons.txt   上游许可全文

并把 `CREDITS.txt` 复制到 `tools/CREDITS-icons.txt`，由 `tools/make_zip.ps1` 放到
可执行文件旁边。映射到 `SELF` 的种类使用本项目自绘的字形
（`self__<name>.svg`，手写，从不下载）。

图标为 CC BY 3.0（两位作者以 CC0 发布）：任何交付给别人的构建都必须保留署名文件。
"""
from __future__ import annotations

import json
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

SHA = "82d948812bfe3f269ef8f731dcdb07b08160edc4"
TREE_URL = f"https://api.github.com/repos/game-icons/icons/git/trees/{SHA}?recursive=1"
RAW_URL = f"https://raw.githubusercontent.com/game-icons/icons/{SHA}"
LICENCE_URL = f"{RAW_URL}/license.txt"
# 同一个 slug 出现在多个作者名下时，取本项目所采用的那一套作者。`badges` 和
# `various-artists` 目录不使用：许可里没有为它们列出作者。
PREFER = ["delapouite", "lorc", "sbed", "skoll", "quoting", "priorblue", "caro-asercion", "aussiesim", "cathelineau"]

# 本项目自绘的字形：`assets/icons/` 中的文件主名 -> 署名文件里的名称。
SELF_DRAWN = {"self__drawers": "抽屉柜"}
# 种类使用自绘字形时映射到的值。
SELF = "self:drawers"

# (category, subcategory) -> 图标 slug；使用本项目自绘字形时为 SELF。
KINDS: dict[tuple[str, str], str] = {
    ("containers", "ammo_crate"): "ammo-box",
    ("containers", "android"): "android-mask",
    ("containers", "arc_courier"): "delivery-drone",
    ("containers", "arc_husk"): "metal-golem-head",
    ("containers", "arc_probe"): "radar-dish",
    ("containers", "bag"): "backpack",
    ("containers", "baron_husk"): "golem-head",
    ("containers", "base_container"): "cargo-crate",
    ("containers", "basket"): "basket",
    ("containers", "box"): "cardboard-box",
    ("containers", "breachable_container"): "wooden-crate",
    ("containers", "car"): "city-car",
    ("containers", "combat_supplies"): "shield",
    ("containers", "computer"): "laptop",
    ("containers", "deforester_husk"): "chainsaw",
    ("containers", "drawers_cabinets"): SELF,
    ("containers", "electrical_container"): "electric",
    ("containers", "frozen_raider_cache"): "snowflake-1",
    ("containers", "hurricane_cache"): "tornado",
    ("containers", "industrial_container"): "barrel",
    ("containers", "kitchen_cabinet"): "fridge",
    ("containers", "locker"): "lockers",
    ("containers", "med_crate"): "first-aid-kit",
    ("containers", "raider_cache"): "knapsack",
    ("containers", "rocketeer_husk"): "rocket",
    ("containers", "security_breach"): "strongbox",
    ("containers", "suitcase"): "suitcase",
    ("containers", "utility_crate"): "grenade",
    ("containers", "wasp_husk"): "bee",
    ("containers", "weapon_case"): "rifle",
    ("events", "antenna"): "radio-tower",
    ("events", "assessor"): "eye-target",
    ("events", "bird"): "nest-birds",
    ("events", "bunker"): "bunker",
    ("events", "calibrated_transmitter"): "aerial-signal",
    ("events", "car_alarm"): "siren",
    ("events", "carrier_hatch"): "anchor",
    ("events", "dig_spot"): "spade",
    ("events", "drop_in_loot"): "parachute",
    ("events", "emperor_payload"): "incoming-rocket",
    ("events", "flash_freeze"): "frozen-block",
    ("events", "frigate_cargo"): "cargo-ship",
    ("events", "harvester"): "farm-tractor",
    ("events", "locked_gate_key"): "key",
    ("events", "mine"): "land-mine",
    ("events", "piano"): "grand-piano",
    ("events", "puzzle_button"): "puzzle",
    ("events", "security_camera"): "cctv-camera",
    ("events", "ship_model"): "sailboat",
    ("events", "snow_dig_spot"): "trench-spade",
    ("events", "snow_pile"): "snowman",
    ("events", "snowblind_dig_spot"): "all-seeing-eye",
    ("events", "snowblind_snow_pile"): "snowflake-1",
    ("locations", "antenna"): "radio-tower",
    ("locations", "breach_room"): "broken-wall",
    ("locations", "button"): "button-finger",
    ("locations", "emergency_shelter"): "fallout-shelter",
    ("locations", "extraction"): "exit-door",
    ("locations", "field_crate"): "cardboard-box",
    ("locations", "field_depot"): "warehouse",
    ("locations", "fuel-cell"): "battery-100",
    ("locations", "gondola_landing"): "ropeway",
    ("locations", "hatch"): "floor-hatch",
    ("locations", "locked_room"): "padlock",
    ("locations", "mast_lift"): "elevator",
    ("locations", "metro_entrance"): "subway",
    ("locations", "metro_station"): "subway-train",
    ("locations", "mountaineers_detector"): "compass",
    ("locations", "player_spawn"): "corner-flag",
    ("locations", "raider_camp"): "campfire",
    ("locations", "supply_station"): "phone",
    ("locations", "zipline"): "pulley-hook",
    ("nature", "agave"): "agave",
    ("nature", "apricot"): "peach",
    ("nature", "candleberries"): "cherry",
    ("nature", "fertilizer"): "fertilizer-bag",
    ("nature", "great-mullein"): "flower-star",
    ("nature", "lemons"): "lemon",
    ("nature", "moss"): "fern",
    ("nature", "mushroom"): "mushroom",
    ("nature", "olive"): "olive",
    ("nature", "prickly-pear"): "cactus",
    ("nature", "roots"): "plant-roots",
}
# 分类的字形：工具栏的分类胶囊，以及数据包新增的、本构建不认识的种类。
CATEGORY_ICONS = {"containers": "cardboard-box", "locations": "position-marker", "nature": "sprout", "events": "megaphone"}


def fetch(url: str, tries: int = 5) -> bytes:
    last: Exception | None = None
    for i in range(tries):
        try:
            with urllib.request.urlopen(url, timeout=40) as response:
                return response.read()
        except (urllib.error.URLError, OSError) as error:
            last = error
            time.sleep(0.8 * (i + 1))
    raise SystemExit(f"cannot fetch {url}: {last}")


def owners() -> dict[str, list[str]]:
    tree = json.loads(fetch(TREE_URL))
    out: dict[str, list[str]] = {}
    for node in tree["tree"]:
        if node["path"].endswith(".svg"):
            author, name = node["path"][:-4].split("/", 1)
            out.setdefault(name, []).append(author)
    return out


def pick(authors: list[str]) -> str:
    for preferred in PREFER:
        if preferred in authors:
            return preferred
    return authors[0]


def module(order: list[tuple[str, str, str]], index: dict[str, int], self_index: dict[str, int]) -> str:
    n = len(order) + len(SELF_DRAWN)
    lines = [
        "//! Resource icons: the glyph of every marker kind.",
        "//!",
        "//! The glyphs are the SVG files in `assets/icons/`: game-icons.net (CC BY 3.0; two authors",
        "//! release under CC0) and the few this project draws itself. They are embedded so the",
        "//! executable stays a single file.",
        "//!",
        "//! Generated by `tools/vendor_icons.py`. To change a glyph, edit the kind → icon table in",
        "//! that script and run it; do not edit the tables below by hand.",
        "",
        "use std::collections::HashMap;",
        "use std::sync::OnceLock;",
        "",
        "/// The full-square background path every icon file starts with; it is not drawn.",
        "#[cfg(test)]",
        "const BACKGROUND_PATH: &str = \"<path d=\\\"M0 0h512v512H0z\\\"/>\";",
        "/// Where the white glyph path starts, up to and including the opening quote of its `d`.",
        "const GLYPH_PATH: &str = \"<path fill=\\\"#fff\\\" d=\\\"\";",
        "",
        "/// One glyph.",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub struct Icon {",
        "    /// Author and name, as in `assets/icons/` and in the credits.",
        "    pub name: &'static str,",
        "    /// The icon's SVG file.",
        "    pub svg: &'static str,",
        "}",
        "",
        "/// Every glyph, the self-drawn ones last.",
        f"pub const ICONS: [Icon; {n}] = [",
    ]
    for author, slug, name in order:
        lines.append(f'    Icon {{ name: "{author}/{slug}", svg: include_str!("../assets/icons/{name}") }},')
    for stem in SELF_DRAWN:
        lines.append(f'    Icon {{ name: "self/{stem.removeprefix("self__")}", svg: include_str!("../assets/icons/{stem}.svg") }},')
    lines += [
        "];",
        "",
        "/// The glyph of every kind of the builtin kind table, by `(category, subcategory)`.",
        f"const KIND_ICONS: [(&str, &str, u16); {len(KINDS)}] = [",
    ]
    for (category, sub), slug in sorted(KINDS.items()):
        at = self_index[slug.removeprefix("self:")] if slug.startswith("self:") else index[slug]
        lines.append(f'    ("{category}", "{sub}", {at}),')
    lines += [
        "];",
        "",
        "/// The glyph of a category: the toolbar's category pill, and a kind a data pack adds that",
        "/// this build does not know.",
        f"const CATEGORY_ICONS: [(&str, u16); {len(CATEGORY_ICONS)}] = [",
    ]
    for category, slug in sorted(CATEGORY_ICONS.items()):
        lines.append(f'    ("{category}", {index[slug]}),')
    lines += [
        "];",
        "",
        "/// The glyph of a kind, by the kind table's `(category, subcategory)`.",
        "pub fn for_kind(category: &str, subcategory: &str) -> u16 {",
        "    static MAP: OnceLock<HashMap<(&'static str, &'static str), u16>> = OnceLock::new();",
        "    let map = MAP.get_or_init(|| KIND_ICONS.iter().map(|&(c, s, i)| ((c, s), i)).collect());",
        "    map.get(&(category, subcategory)).copied().unwrap_or_else(|| for_category(category))",
        "}",
        "",
        "/// The glyph of a category.",
        "pub fn for_category(category: &str) -> u16 {",
        "    CATEGORY_ICONS",
        "        .iter()",
        "        .find(|(c, _)| *c == category)",
        "        .map(|(_, i)| *i)",
        "        .unwrap_or(0)",
        "}",
        "",
        "/// The glyph's path data in an icon file: what follows the opening quote of the white path's `d`.",
        "pub fn glyph_path(svg: &str) -> Option<&str> {",
        "    let start = svg.find(GLYPH_PATH)? + GLYPH_PATH.len();",
        "    let end = start + svg[start..].find('\"')?;",
        "    let d = &svg[start..end];",
        "    (!d.is_empty() && !d.contains(\"M0 0h512v512H0z\")).then_some(d)",
        "}",
        "",
        "/// The SVG of an icon's glyph alone on a 512-unit square, without the background the icon",
        "/// file paints: the path filled with `fill` (`#rrggbb`) at `opacity`, over a stroke of",
        "/// `outline` (colour, width in user units) when one is given.",
        "pub fn glyph_svg(icon: u16, fill: &str, opacity: f32, outline: Option<(&str, f32)>) -> Option<String> {",
        "    let d = glyph_path(ICONS.get(icon as usize)?.svg)?;",
        "    let stroke = outline.map_or(String::new(), |(color, width)| {",
        "        format!(",
        "            \"<path fill=\\\"none\\\" stroke=\\\"{color}\\\" stroke-width=\\\"{width:.1}\\\" stroke-opacity=\\\"0.600\\\" stroke-linejoin=\\\"round\\\" d=\\\"{d}\\\"/>\"",
        "        )",
        "    });",
        "    Some(format!(",
        "        \"<svg xmlns=\\\"http://www.w3.org/2000/svg\\\" viewBox=\\\"0 0 512 512\\\">{stroke}<path fill=\\\"{fill}\\\" fill-opacity=\\\"{opacity:.3}\\\" d=\\\"{d}\\\"/></svg>\"",
        "    ))",
        "}",
        "",
        "#[cfg(test)]",
        "mod tests {",
        "    use super::*;",
        "",
        "    #[test]",
        "    fn every_icon_is_a_background_and_one_glyph_path_on_a_512_square() {",
        "        for (i, icon) in ICONS.iter().enumerate() {",
        "            assert_eq!(icon.svg.matches(BACKGROUND_PATH).count(), 1, \"{} has no background path\", icon.name);",
        "            assert_eq!(icon.svg.matches(GLYPH_PATH).count(), 1, \"{} has no white glyph path\", icon.name);",
        "            assert!(icon.svg.starts_with(\"<svg xmlns=\\\"http://www.w3.org/2000/svg\\\" viewBox=\\\"0 0 512 512\\\">\"), \"{}\", icon.name);",
        "            let d = glyph_path(icon.svg).unwrap_or_else(|| panic!(\"{} has no glyph path\", icon.name));",
        "            // A path starts with a move, absolute (`M`) or relative (`m`).",
        "            assert!(d.starts_with(['M', 'm']), \"{}: {d}\", icon.name);",
        "            let svg = glyph_svg(i as u16, \"#ffffff\", 0.95, None).expect(\"glyph\");",
        "            let outlined = glyph_svg(i as u16, \"#ffffff\", 0.95, Some((\"#000000\", 46.0))).expect(\"glyph\");",
        "            assert!(outlined.contains(\"stroke=\\\"#000000\\\"\") && outlined.contains(\"stroke-width=\\\"46.0\\\"\"), \"{outlined}\");",
        "            assert_eq!(outlined.matches(\"<path\").count(), 2);",
        "            assert_eq!(svg.matches(\"<path\").count(), 1);",
        "            assert!(svg.starts_with(\"<svg \") && svg.ends_with(\"</svg>\") && svg.contains(\"fill=\\\"#ffffff\\\"\"), \"{svg}\");",
        "            assert!(svg.contains(\"fill-opacity=\\\"0.950\\\"\"), \"{svg}\");",
        "            assert!(!svg.contains(\"M0 0h512v512H0z\"));",
        "        }",
        "    }",
        "",
        "    #[test]",
        "    fn every_kind_has_its_own_glyph_and_a_new_kind_falls_back_to_its_category() {",
        "        let table = arcradar_core::kinds::KindTable::builtin();",
        "        let mut seen = HashMap::new();",
        "        for id in 0..table.len() as u16 {",
        "            let kind = table.get(id).expect(\"kind\");",
        "            let icon = for_kind(&kind.category, &kind.subcategory);",
        "            assert!((icon as usize) < ICONS.len(), \"{} -> {icon}\", kind.subcategory);",
        "            assert!(seen.insert((kind.category.clone(), kind.subcategory.clone()), icon).is_none());",
        "        }",
        "        assert_eq!(seen.len(), KIND_ICONS.len(), \"the table names a kind the kind table does not have\");",
        "        // A kind this build does not know still gets a glyph, and so does a category it",
        "        // does not know.",
        "        for category in [\"containers\", \"locations\", \"nature\", \"events\", \"quests\"] {",
        "            assert!((for_kind(category, \"not_a_kind\") as usize) < ICONS.len());",
        "        }",
        "        for (_, icon) in CATEGORY_ICONS {",
        "            assert!((icon as usize) < ICONS.len());",
        "        }",
        "    }",
        "",
        "    #[test]",
        "    fn a_file_without_the_glyph_path_has_no_glyph() {",
        "        assert_eq!(glyph_path(\"<svg></svg>\"), None);",
        "        assert_eq!(glyph_path(\"<path fill=\\\"#fff\\\" d=\\\"\\\"/>\"), None);",
        "        assert_eq!(glyph_path(\"<path fill=\\\"#fff\\\" d=\\\"M0 0h512v512H0z\\\"/>\"), None);",
        "        assert_eq!(glyph_svg(ICONS.len() as u16, \"#ffffff\", 1.0, None), None);",
        "    }",
        "}",
        "",
    ]
    return "\n".join(lines)


def credits(order: list[tuple[str, str, str]]) -> str:
    authors = sorted({author for author, _, _ in order})
    lines = [
        "ArcRadar — 图标署名 / Icon credits",
        "=================================",
        "",
        "资源点位图标里的字形取自 game-icons.net（https://game-icons.net），按 CC BY 3.0 使用。",
        "Icons made by " + ", ".join(authors) + ".",
        "",
        f"来源：https://github.com/game-icons/icons ，提交 {SHA}。",
        "许可全文见同目录 LICENSE-game-icons.txt；许可条款见 https://creativecommons.org/licenses/by/3.0/ 。",
        "",
        "改动说明（CC BY 3.0 要求注明）：图标文件原样保存；运行时只取其中的字形路径，去掉整幅",
        "背景路径，并把填充色改成白色或深色后缩放到徽章内显示。",
        "",
        "按作者列出的图标（作者 / 图标名 / 源文件）：",
    ]
    for author, slug, name in order:
        lines.append(f"  {author} / {slug} / {name}")
    lines += [
        "",
        "本项目自绘的字形（不属于 game-icons.net）：",
    ]
    for stem, zh in SELF_DRAWN.items():
        lines.append(f"  {stem}.svg — {zh}")
    lines.append("")
    return "\n".join(lines)


def main() -> int:
    repo = Path(__file__).resolve().parent.parent
    assets = repo / "src/arcradar-app/assets/icons"
    assets.mkdir(parents=True, exist_ok=True)
    table = owners()

    wanted = sorted({s for s in KINDS.values() if not s.startswith("self:")} | set(CATEGORY_ICONS.values()))
    files: dict[str, tuple[str, str]] = {}
    for slug in wanted:
        if slug not in table:
            print(f"error: {slug} is not in the pinned tree", file=sys.stderr)
            return 1
        author = pick(table[slug])
        name = f"{author}__{slug}.svg"
        target = assets / name
        if not target.exists():
            target.write_bytes(fetch(f"{RAW_URL}/{author}/{slug}.svg"))
        files[slug] = (author, name)
    for stem in SELF_DRAWN:
        if not (assets / f"{stem}.svg").is_file():
            print(f"error: {stem}.svg is missing", file=sys.stderr)
            return 1

    licence = assets / "LICENSE-game-icons.txt"
    if not licence.exists():
        licence.write_bytes(fetch(LICENCE_URL))

    order = sorted((author, slug, name) for slug, (author, name) in files.items())
    index = {slug: i for i, (_, slug, _) in enumerate(order)}
    self_index = {stem.removeprefix("self__"): len(order) + i for i, stem in enumerate(SELF_DRAWN)}
    (repo / "src/arcradar-app/src/icons.rs").write_text(module(order, index, self_index), encoding="utf-8", newline="\n")

    text = credits(order)
    (assets / "CREDITS.txt").write_text(text, encoding="utf-8-sig", newline="\r\n")
    (repo / "tools/CREDITS-icons.txt").write_text(text, encoding="utf-8-sig", newline="\r\n")

    used = {n[:-4] for _, _, n in order} | set(SELF_DRAWN)
    stale = sorted(p.name for p in assets.glob("*.svg") if p.stem not in used)
    if stale:
        print("not referenced by the table any more:", ", ".join(stale))
    print(
        f"{len(order)} icons from game-icons.net ({', '.join(sorted({a for a, _, _ in order}))}), "
        f"{len(SELF_DRAWN)} self-drawn, {len(KINDS)} kinds"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
