//! Synthetic board records wrapped in an independent compound file writer.

use ecad_model::Design;
use std::io::{Cursor, Write as _};

/// A record preceded by its four-byte little-endian length.
pub fn block(out: &mut Vec<u8>, payload: &[u8]) {
    out.extend(u32::try_from(payload.len()).unwrap().to_le_bytes());
    out.extend(payload);
}

/// A bare storage name stands for its `Data` stream.
#[track_caller]
pub fn compound(streams: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cf = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    for &(name, bytes) in streams {
        let path = if name.contains('/') {
            name.to_owned()
        } else {
            format!("{name}/Data")
        };
        let (storage, _) = path.rsplit_once('/').unwrap();
        cf.create_storage_all(storage).unwrap();
        cf.create_stream(&path).unwrap().write_all(bytes).unwrap();
    }
    cf.into_inner().into_inner()
}

/// Read the board with a `Board6` record built from the supplied properties.
#[track_caller]
pub fn document(path: &str, streams: &[(&str, &[u8])], board_props: &str) -> Design {
    let mut props = Vec::new();
    block(&mut props, board_props.as_bytes());
    let mut all = streams.to_vec();
    all.push(("Board6", &props));
    altium_tools::read_pcbdoc(path, &compound(&all)).unwrap()
}
