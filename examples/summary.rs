//! Prints what the reader found in an Altium file.

fn mm(v: i64) -> f64 {
    v as f64 / 1e6
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: summary <file> [--dump]");
    let dump = std::env::args().any(|a| a == "--dump");
    let bytes = std::fs::read(&path).expect("read file");
    let design = altium_tools::read_any(&path, &bytes).expect("parse");
    if let Some(b) = &design.board {
        println!(
            "board: {} copper layers, {} components, {} pads, {} tracks, {} vias, {} zones, {} graphics, {} texts, {} nets, {} outlines, {} cutouts, {} models",
            b.copper_layer_count,
            b.components.len(),
            b.pads.len(),
            b.tracks.len(),
            b.vias.len(),
            b.zones.len(),
            b.graphics.len(),
            b.texts.len(),
            b.nets.len(),
            b.outlines.len(),
            b.cutouts.len(),
            b.components.iter().filter(|c| !c.models.is_empty()).count(),
        );
        let bb = b.bbox();
        println!("bbox: {:.2} x {:.2} mm", mm(bb.width()), mm(bb.height()));
        if dump {
            let net = |n: Option<ecad_model::board::NetId>| {
                n.map_or("-".to_string(), |n| b.nets[n].name.clone())
            };
            for p in &b.pads {
                println!(
                    "pad {} {:?} at ({:.3},{:.3}) size {:.3}x{:.3} {:?} rot {} net {}",
                    p.number,
                    p.kind,
                    mm(p.position.x),
                    mm(p.position.y),
                    mm(p.size.width),
                    mm(p.size.height),
                    p.shape,
                    p.rotation,
                    net(p.net)
                );
            }
            for t in &b.tracks {
                println!(
                    "track {:?} w {:.3} {:?} net {}",
                    t.layer,
                    mm(t.width),
                    t.shape,
                    net(t.net)
                );
            }
            for v in &b.vias {
                println!(
                    "via ({:.3},{:.3}) d {:.3} drill {:.3} net {}",
                    mm(v.position.x),
                    mm(v.position.y),
                    mm(v.diameter),
                    mm(v.drill),
                    net(v.net)
                );
            }
            for g in &b.graphics {
                println!("graphic {:?} {:?}", g.layer, g.shape);
            }
            for t in &b.texts {
                println!(
                    "text {:?} {:?} {:?} at ({:.3},{:.3})",
                    t.role,
                    t.layer,
                    t.text.text,
                    mm(t.text.position.x),
                    mm(t.text.position.y)
                );
            }
            for c in &b.components {
                println!(
                    "component {} {:?} at ({:.3},{:.3}) rot {} {:?}",
                    c.designator,
                    c.footprint,
                    mm(c.position.x),
                    mm(c.position.y),
                    c.rotation,
                    c.side
                );
            }
        }
    }
    for f in &design.footprints {
        let c = &f.components[0];
        println!(
            "footprint {}: {} pads, {} graphics, {} texts, {} models, {} zones",
            c.footprint,
            f.pads.len(),
            f.graphics.len(),
            f.texts.len(),
            c.models.len(),
            f.zones.len()
        );
    }
    if let Some(s) = &design.schematic {
        for sheet in &s.sheets {
            let pins: usize = sheet.symbols.iter().map(|s| s.pins.len()).sum();
            println!(
                "sheet {}: {} symbols, {} pins, {} wires, {} buses, {} labels, {} junctions, {} sheet symbols, {} graphics, {} texts, {} images",
                sheet.name,
                sheet.symbols.len(),
                pins,
                sheet.wires.len(),
                sheet.buses.len(),
                sheet.labels.len(),
                sheet.junctions.len(),
                sheet.sheet_symbols.len(),
                sheet.graphics.len(),
                sheet.texts.len(),
                sheet.images.len()
            );
            if dump {
                for sym in &sheet.symbols {
                    println!(
                        "symbol {} {:?} lib {} footprint {:?} pins {}",
                        sym.designator,
                        sym.value,
                        sym.lib_id,
                        sym.footprint,
                        sym.pins.len()
                    );
                }
                for l in &sheet.labels {
                    println!("label {:?} {:?} {:?}", l.kind, l.shape, l.text.text);
                }
            }
        }
    }
    for sym in &design.symbols {
        println!(
            "symbol {}: {} pins, {} graphics, {} fields",
            sym.lib_id,
            sym.pins.len(),
            sym.graphics.len(),
            sym.fields.len()
        );
    }
    for d in &design.diagnostics {
        println!("{:?} {}: {}", d.severity, d.code, d.message);
    }
}
