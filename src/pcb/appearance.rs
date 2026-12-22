//! Authored physical finishes and the 3D coating colors in Board6.

use crate::props::{Props, bgr};
use ecad_model::board::Board;
use ecad_model::geometry::Color;
use ecad_model::layer::{Layer, Side, StackEntry, StackMaterial};

pub(super) fn color(text: &str) -> Option<Color> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix('#') {
        if hex.len() != 6 {
            return None;
        }
        let value = u32::from_str_radix(hex, 16).ok()?;
        return Some(Color::rgb(
            (value >> 16) as u8,
            (value >> 8) as u8,
            value as u8,
        ));
    }
    // Decimal Delphi TColor values are in BBGGRR order, including zero (black).
    text.parse::<i64>().ok().map(bgr)
}

pub(super) fn material_color(props: &Props, prefix: &str) -> Option<Color> {
    ["MATERIALCOLOR", "MATERIAL_COLOR"]
        .iter()
        .find_map(|key| props.get(&format!("{prefix}{key}")).and_then(color))
}

fn finish(props: &Props) -> Option<&str> {
    for key in ["SURFACEFINISH", "SURFACE_FINISH"] {
        if let Some(name) = props.get(key).map(str::trim).filter(|s| !s.is_empty()) {
            return Some(name);
        }
    }
    // A single board-wide finish cannot describe conflicting per-layer values.
    // The first layer's spelling counts, whatever the order of the map.
    let mut names: Vec<_> = props
        .iter()
        .filter(|(key, _)| {
            key.starts_with("V9_STACK_LAYER")
                && (key.ends_with("_SURFACEFINISH") || key.ends_with("_SURFACE_FINISH"))
        })
        .map(|(key, value)| (key.len(), key, value.trim()))
        .filter(|(_, _, value)| !value.is_empty())
        .collect();
    names.sort_unstable();
    let (_, _, name) = *names.first()?;
    names
        .iter()
        .all(|(_, _, n)| n.eq_ignore_ascii_case(name))
        .then_some(name)
}

pub(super) fn apply(board: &mut Board, props: &Props) {
    board.finish = finish(props).map(str::to_owned);
    let config = Props::parse(props.str("3DCONFIGURATION").replace('`', "|").as_bytes());
    let find = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| config.get(key).or_else(|| props.get(key)).and_then(color))
    };
    // A display tint is not a process name. Keep it separate from Board.finish.
    if let Some(tint) = find(&["CFG3D.COPPERCOLOR"]) {
        for row in &mut board.stackup {
            if row.material == StackMaterial::Copper {
                row.color = Some(tint);
            }
        }
    }
    for (side, mask, silk) in [
        (
            Side::Top,
            find(&[
                "CFG3D.TOPSOLDERMASKCOLOR",
                "SOLDERMASKTOPCOLOR",
                "TOPSOLDERMASKCOLOR",
            ]),
            find(&["CFG3D.TOPSILKSCREENCOLOR"]),
        ),
        (
            Side::Bottom,
            find(&[
                "CFG3D.BOTSOLDERMASKCOLOR",
                "CFG3D.BOTTOMSOLDERMASKCOLOR",
                "SOLDERMASKBOTTOMCOLOR",
                "BOTTOMSOLDERMASKCOLOR",
            ]),
            find(&["CFG3D.BOTSILKSCREENCOLOR", "CFG3D.BOTTOMSILKSCREENCOLOR"]),
        ),
    ] {
        for (layer, material, tint) in [
            (Layer::SolderMask(side), StackMaterial::SolderMask, mask),
            (Layer::Silkscreen(side), StackMaterial::Silkscreen, silk),
        ] {
            let entry = board
                .stackup
                .iter_mut()
                .find(|row| row.layer == Some(layer));
            let effective = if let Some(row) = entry {
                row.color = tint.or(row.color);
                row.color
            } else if let Some(color) = tint {
                // Older stacks omit coating rows. Keep the side without adding thickness.
                let entry = StackEntry {
                    layer: Some(layer),
                    material,
                    thickness: 0,
                    name: String::new(),
                    color: Some(color),
                    ..StackEntry::default()
                };
                let index = if side == Side::Top {
                    usize::from(
                        material == StackMaterial::SolderMask
                            && board
                                .stackup
                                .first()
                                .is_some_and(|r| r.layer == Some(Layer::Silkscreen(side))),
                    )
                } else {
                    board.stackup.len()
                        - usize::from(
                            material == StackMaterial::SolderMask
                                && board
                                    .stackup
                                    .last()
                                    .is_some_and(|r| r.layer == Some(Layer::Silkscreen(side))),
                        )
                };
                board.stackup.insert(index, entry);
                Some(color)
            } else {
                None
            };
            let default = if material == StackMaterial::SolderMask {
                &mut board.mask_color
            } else {
                &mut board.silkscreen_color
            };
            if default.is_none() {
                *default = effective;
            }
        }
    }
}
