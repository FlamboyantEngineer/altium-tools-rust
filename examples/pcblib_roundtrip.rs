//! Reads `.PcbLib` files, writes their footprints into a new library and reads that back,
//! printing per footprint whether pads, graphics and models survived.
//!
//! `cargo run --example pcblib_roundtrip -- IN.PcbLib... [--out OUT.PcbLib]`

use altium_tools::write::{LibraryOptions, pcblib};

fn summary(b: &ecad_model::board::Board) -> String {
    let mut pads: Vec<String> = b
        .pads
        .iter()
        .map(|p| {
            format!(
                "{} {:?} {:?} {:?} {:.1} {:?} {:?} {:?} {:?}",
                p.number, p.kind, p.position, p.size, p.rotation, p.shape, p.drill, p.mask, p.paste
            )
        })
        .collect();
    pads.sort();
    let mut graphics: Vec<String> = b
        .graphics
        .iter()
        .map(|g| {
            format!(
                "{:?} {:?} {} {}",
                g.layer, g.shape, g.stroke.width, g.filled
            )
        })
        .collect();
    graphics.sort();
    let models: Vec<String> = b
        .components
        .iter()
        .flat_map(|c| &c.models)
        .map(|m| match &m.source {
            ecad_model::board::ModelSource::Embedded { name, data } => {
                format!("{name} {} {:?} {:?}", data.len(), m.offset, m.rotation)
            }
            other => format!("{other:?}"),
        })
        .collect();
    format!(
        "{}\n{}\n{}",
        pads.join("\n"),
        graphics.join("\n"),
        models.join("\n")
    )
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let out = args.iter().position(|a| a == "--out").map(|i| {
        let o = args[i + 1].clone();
        args.drain(i..=i + 1);
        o
    });
    let mut boards = Vec::new();
    for path in &args {
        let bytes = std::fs::read(path).expect("read");
        let design = altium_tools::read_pcblib(path, &bytes).expect("parse");
        boards.extend(design.footprints);
    }
    let written = pcblib(
        &boards,
        &LibraryOptions {
            file_name: "roundtrip.PcbLib".to_owned(),
        },
    );
    for d in &written.diagnostics {
        println!("note: {}", d.message);
    }
    if let Some(out) = out {
        std::fs::write(out, &written.bytes).expect("write");
    }
    let back = altium_tools::read_pcblib("roundtrip.PcbLib", &written.bytes).expect("reread");
    for d in &back.diagnostics {
        println!("reread diagnostic: {} {}", d.code, d.message);
    }
    for (a, b) in boards.iter().zip(&back.footprints) {
        let name = &a.components[0].footprint;
        let (sa, sb) = (summary(a), summary(b));
        if sa == sb {
            println!("{name}: same");
        } else {
            println!("{name}: DIFFERENT");
            for (la, lb) in sa.lines().zip(sb.lines()) {
                if la != lb {
                    println!("  - {la}\n  + {lb}");
                }
            }
            let (na, nb) = (sa.lines().count(), sb.lines().count());
            if na != nb {
                println!("  lines {na} -> {nb}");
            }
        }
    }
    println!(
        "{} footprints in, {} out",
        boards.len(),
        back.footprints.len()
    );
}
