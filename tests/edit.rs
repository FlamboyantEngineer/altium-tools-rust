//! Changing boards in place (AT-ED).
#![cfg(feature = "edit")]

mod fixture;

use std::collections::BTreeSet;
use std::io::{Read as _, Write as _};
use std::path::PathBuf;

use altium_tools::edit::{
    BoardBytes, BoardFile, EditError, Keep, change_board, change_fields_in_file, read_board,
};
use ecad_edit::{Change, Options, Snapshot, Target, ViaFinish, run};
use ecad_model::Board;
use ecad_model::board::{Component, Ipc4761, ModelSource, ViaMask, ViaProtection};
use ecad_model::geometry::{Contour, PathSegment, Point, Shape};
use ecad_model::layer::{Layer, LayerSpan, Side};

fn sample() -> Vec<u8> {
    std::fs::read("tests/samples/simple.PcbDoc").unwrap()
}

/// Every stream of a compound file.
fn streams(bytes: &[u8]) -> Vec<(PathBuf, Vec<u8>)> {
    let mut cf = cfb::CompoundFile::open(std::io::Cursor::new(bytes)).unwrap();
    let paths: Vec<_> = cf.walk().filter(cfb::Entry::is_stream).collect();
    let paths: Vec<_> = paths.iter().map(|e| e.path().to_owned()).collect();
    let read = |path: PathBuf| {
        let mut data = Vec::new();
        cf.open_stream(&path)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        (path, data)
    };
    paths.into_iter().map(read).collect()
}

fn changed_streams(a: &[u8], b: &[u8]) -> BTreeSet<String> {
    let (a, b) = (streams(a), streams(b));
    assert_eq!(a.len(), b.len());
    let all = a.iter().zip(&b).inspect(|(a, b)| assert_eq!(a.0, b.0));
    let all = all.filter(|(a, b)| a.1 != b.1);
    all.map(|(a, _)| a.0.to_string_lossy().replace('\\', "/"))
        .collect()
}

/// Compares what two boards print. Altium's unit is 2.54 nm and its angles of models have three digits, so
/// numbers may differ by that much.
fn assert_near(what: &str, a: &impl std::fmt::Debug, b: &impl std::fmt::Debug) {
    let (a, b) = (format!("{a:?}"), format!("{b:?}"));
    let words = |s: &str| -> Vec<String> {
        let ends = |c: char| !(c.is_alphanumeric() || c == '.' || c == '-');
        s.split_inclusive(ends).map(str::to_owned).collect()
    };
    let (wa, wb) = (words(&a), words(&b));
    assert_eq!(wa.len(), wb.len(), "{what}:\n{a:.500}\n{b:.500}");
    for (i, (x, y)) in wa.iter().zip(&wb).enumerate() {
        if x == y {
            continue;
        }
        let number = |s: &str| s.trim_end_matches([',', ')', ']', ' ', '}']).parse::<f64>();
        let near = match (number(x), number(y)) {
            (Ok(x), Ok(y)) if x.abs() > 1000.0 => (x - y).abs() <= 6.0,
            (Ok(x), Ok(y)) => {
                let turn = (x - y).abs() % 360.0;
                turn.min(360.0 - turn) < 0.002 || (x - y).abs() <= 6.0 && x.fract() == 0.0
            }
            _ => false,
        };
        let from = i.saturating_sub(30);
        assert!(
            near,
            "{what}: {x} {y}\n{}\n{}",
            wa[from..=i].concat(),
            wb[from..=i].concat()
        );
    }
}

// Formatting a whole board and splitting it into words at once can use several GiB.
fn assert_items_near<T: std::fmt::Debug>(what: &str, a: &[T], b: &[T]) {
    assert_eq!(a.len(), b.len(), "{what}");
    for (x, y) in a.iter().zip(b) {
        assert_near(what, x, y);
    }
}

/// The part with only the center of round bodies, whose outline can start at any of its points, and the box
/// of others, where rounding can add or close a gap of a nanometre.
fn simple(part: &Component) -> Component {
    let mut part = part.clone();
    for model in &mut part.models {
        if let ModelSource::Extruded { outline, .. } = &mut model.source {
            let round = outline.segments.len() <= 2;
            *outline = match outline.segments.first() {
                Some(PathSegment::Arc { center, .. }) if round => Contour::from_points(&[*center]),
                _ => {
                    let b = outline.bbox();
                    Contour::from_points(&[b.min, b.max])
                }
            };
        }
    }
    part
}

/// Turns and shifts every part that can be moved, and compares with the plan.
fn move_all(name: &str, bytes: &[u8]) -> usize {
    let start = read_board(name, bytes).unwrap();
    for (turn, dx) in [(90.0, 0), (0.0, 2_540_000), (33.0, -1_270_000)] {
        let parts = start.ids.components.iter().zip(&start.board.components);
        let moves = parts.filter_map(|(id, c)| {
            Some(Change::MoveComponent {
                id: id.clone()?,
                position: c.position + Point::new(dx, 2 * dx),
                rotation: c.rotation + turn,
            })
        });
        let moves: Vec<_> = moves.collect();
        let changed = change_board(name, bytes, &moves).unwrap();
        let now = read_board(name, &changed.bytes).unwrap();
        let plan = start.with(&moves).unwrap();
        let (a, b) = (&plan.board, &now.board);
        for (x, y) in a.components.iter().zip(&b.components) {
            let (x, y) = (&simple(x), &simple(y));
            assert_near(&format!("{name} {}", x.designator), x, y);
        }
        assert_items_near("pads", &a.pads, &b.pads);
        assert_items_near("tracks", &a.tracks, &b.tracks);
        assert_items_near("vias", &a.vias, &b.vias);
        assert_items_near("texts", &a.texts, &b.texts);
        assert_eq!(a.graphics.len(), b.graphics.len());
        for (x, y) in a.graphics.iter().zip(&b.graphics) {
            // Rounding can add or close a gap of a nanometre between corners, and openings are calculated
            // from their shape again.
            if let (Shape::Polygon(p), Shape::Polygon(q)) = (&x.shape, &y.shape) {
                assert_eq!((x.layer, x.component), (y.layer, y.component));
                let (p, q) = (p.outline.bbox(), q.outline.bbox());
                assert!(p.min.distance(q.min).max(p.max.distance(q.max)) < 1000.0);
                continue;
            }
            assert_near("graphics", x, y);
        }
        assert_items_near("zones", &a.zones, &b.zones);
    }
    start.ids.components.iter().flatten().count()
}

fn some_track(s: &Snapshot) -> Option<usize> {
    let tracks = s.board.tracks.iter().zip(&s.ids.tracks);
    let line = |(t, id): (&ecad_model::board::Track, &Option<String>)| {
        id.is_some() && t.net.is_some() && matches!(t.shape, Shape::Line { .. })
    };
    tracks.into_iter().position(line)
}

/// A track is laid again as a line, an arc and a via.
fn reroute(s: &Snapshot) -> Vec<Change> {
    let index = some_track(s).unwrap();
    let track = &s.board.tracks[index];
    let net = track.net.map(|n| s.board.nets[n].name.clone());
    let Shape::Line { start, end } = track.shape else {
        unreachable!()
    };
    vec![
        Change::AddVia {
            position: end,
            diameter: 600_000,
            drill: 300_000,
            span: LayerSpan::THROUGH,
            net: net.clone(),
            finish: None,
        },
        Change::RemoveTrack {
            id: s.ids.tracks[index].clone().unwrap(),
        },
        Change::AddTrack {
            layer: Layer::BOTTOM_COPPER,
            width: 254_000,
            shape: Shape::Line { start, end },
            net: net.clone(),
        },
        Change::AddTrack {
            layer: Layer::TOP_COPPER,
            width: 254_000,
            shape: Shape::Arc {
                center: start,
                radius: 1_000_000,
                start_angle: 30.0,
                sweep: -90.0,
            },
            net,
        },
    ]
}

fn change_copper(name: &str, bytes: &[u8]) {
    let start = read_board(name, bytes).unwrap();
    let changes = reroute(&start);
    let changed = change_board(name, bytes, &changes).unwrap();
    let now = read_board(name, &changed.bytes).unwrap();
    let count = |b: &Board| (b.tracks.len(), b.vias.len(), b.graphics.len(), b.pads.len());
    assert_eq!(
        count(&start.with(&changes).unwrap().board),
        count(&now.board)
    );
    // The ids that came back are those of the new items.
    let [via, line, arc] = &changed.added[..] else {
        panic!("{:?}", changed.added)
    };
    let at = |ids: &[Option<String>], id: &String| {
        ids.iter().position(|i| i.as_ref() == Some(id)).unwrap()
    };
    let old = &start.board.tracks[some_track(&start).unwrap()];
    let new = &now.board.tracks[at(&now.ids.tracks, line)];
    assert_near("line", &old.shape, &new.shape);
    assert_eq!((new.layer, new.net), (Layer::BOTTOM_COPPER, old.net));
    let new = &now.board.tracks[at(&now.ids.tracks, arc)];
    let Shape::Arc {
        start_angle, sweep, ..
    } = new.shape
    else {
        panic!("{new:?}")
    };
    assert_near("arc", &[start_angle, sweep], &[300.0, 90.0]);
    let new = &now.board.vias[at(&now.ids.vias, via)];
    assert_near("via", &(new.diameter, new.drill), &(600_000, 300_000));
    assert_eq!((new.span, new.net), (LayerSpan::THROUGH, old.net));
    assert_eq!(new.layer_diameters, []);

    // Taking it back gives the board of before.
    let back = start.inverse(&changes, &changed.added).unwrap();
    let back = change_board(name, &changed.bytes, &back).unwrap();
    let back = read_board(name, &back.bytes).unwrap();
    assert_eq!(count(&back.board), count(&start.board));
    let copper = |s: &Snapshot| {
        let all = s.board.tracks.iter().map(|t| format!("{t:?}"));
        all.collect::<BTreeSet<_>>()
    };
    let (a, b) = (copper(&start), copper(&back));
    assert_eq!(a, b);
}

/// AT-ED-1.1, AT-ED-2.1, AT-ED-2.2
#[test]
fn copper_is_added_and_removed() {
    let bytes = sample();
    change_copper("simple.PcbDoc", &bytes);
    let start = read_board("simple.PcbDoc", &bytes).unwrap();
    let changed = change_board("simple.PcbDoc", &bytes, &reroute(&start)).unwrap();
    let expected = [
        "/Arcs6/Data",
        "/Arcs6/Header",
        "/Tracks6/Data",
        "/Tracks6/Header",
    ];
    let expected = expected.into_iter().chain(["/Vias6/Data", "/Vias6/Header"]);
    let expected: BTreeSet<_> = expected.map(str::to_owned).collect();
    let mut found = changed_streams(&bytes, &changed.bytes);
    // One track went and one came.
    assert!(!found.contains("/Tracks6/Header"));
    found.insert("/Tracks6/Header".to_owned());
    assert_eq!(found, expected);
    // The pour is not filled again.
    assert!(
        changed
            .diagnostics
            .iter()
            .any(|n| n.message.contains("repour"))
    );

    let same = change_board("simple.PcbDoc", &bytes, &[]).unwrap();
    assert!(changed_streams(&bytes, &same.bytes).is_empty());
}

/// AT-ED-3
#[test]
fn parts_move_with_everything_they_have() {
    let bytes = sample();
    assert_eq!(move_all("simple.PcbDoc", &bytes), 3);
}

/// AT-ED-1.3, AT-ED-2.4
#[test]
fn what_a_file_cannot_hold_is_an_error() {
    let bytes = sample();
    let start = read_board("simple.PcbDoc", &bytes).unwrap();
    let change = |change: Change| change_board("simple.PcbDoc", &bytes, &[change]).is_err();
    assert!(change(Change::RemoveTrack {
        id: "track:0".to_owned()
    }));
    assert!(change(Change::RemoveVia {
        id: "via:9".to_owned()
    }));
    assert!(change(Change::AddTrack {
        layer: Layer::Copper(3),
        width: 200_000,
        shape: Shape::Line {
            start: Point::ZERO,
            end: Point::from_mm(1.0, 0.0)
        },
        net: None,
    }));
    // Tracks of parts are not listed for removal.
    let own = start.board.tracks.iter().zip(&start.ids.tracks);
    assert!(
        own.into_iter()
            .all(|(t, id)| t.component.is_none() || id.is_none())
    );
}

/// AT-ED-5
#[test]
fn a_file_is_changed_as_a_whole() {
    let dir = fixture::Fixture::new();
    let path = dir.join("board.PcbDoc");
    std::fs::write(&path, sample()).unwrap();
    let mut file = BoardFile::new(&path);
    let start = file.read().unwrap();
    let mut changes = reroute(&start);
    // The arc runs over other copper.
    changes.pop();

    // Meanwhile Altium saves the same design with other bytes, and with a part elsewhere.
    let name = "board.PcbDoc";
    let nets = |c: usize| {
        start
            .board
            .pads
            .iter()
            .filter(move |p| p.component == Some(c))
    };
    let other = (0..3).find(|c| nets(*c).all(|p| p.net.is_none())).unwrap();
    let part = &start.board.components[other];
    let elsewhere = [Change::MoveComponent {
        id: start.ids.components[other].clone().unwrap(),
        position: part.position + Point::from_mm(0.0, -0.5),
        rotation: part.rotation,
    }];
    let saved = change_board(name, &sample(), &elsewhere).unwrap().bytes;
    assert!(matches!(
        {
            std::fs::write(&path, &saved).unwrap();
            file.apply("", &start, &changes)
        },
        Err(ecad_edit::ApplyError::Changed)
    ));
    assert_eq!(std::fs::read(&path).unwrap(), saved);

    let report = run(
        &mut file,
        &start,
        changes.clone(),
        &Options::default(),
        |_, c| panic!("{c:?}"),
    );
    let report = report.unwrap();
    assert_eq!(report.applied.len(), 3, "{report:?}");
    assert_eq!(
        report.changed_meanwhile.first(),
        Some(&ecad_edit::Area::Components)
    );
    assert_eq!(std::fs::read(file.backup()).unwrap(), saved);
    let now = file.read().unwrap();
    assert_near(
        "part",
        &now.board.components[other].position,
        &(part.position + Point::from_mm(0.0, -0.5)),
    );
    assert_eq!(now.board.vias.len(), start.board.vias.len() + 1);
    // Nothing else is left behind.
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
}

/// AT-ED-5.2. An editor can allow reads but prevent replacing its open file.
#[cfg(windows)]
#[test]
fn a_locked_board_keeps_the_previous_backup() {
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt as _;

    let dir = fixture::Fixture::new();
    let path = dir.join("board.PcbDoc");
    let bytes = sample();
    fs::write(&path, &bytes).unwrap();
    let mut file = BoardFile::new(&path);
    let start = file.read().unwrap();
    let changes = reroute(&start);
    let lock = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let error = file.apply("", &start, &changes).unwrap_err();
    assert!(matches!(error, ecad_edit::ApplyError::Failed(_)));
    assert!(!file.backup().exists());
    let previous = file.backup();
    fs::write(&previous, b"previous backup").unwrap();
    // The next available name is distinct from the backup we must preserve.
    let pending = file.backup();
    assert_eq!(pending, dir.join("board.PcbDoc.2.bak"));
    let error = file.apply("", &start, &changes).unwrap_err();
    drop(lock);
    assert!(matches!(error, ecad_edit::ApplyError::Failed(_)));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(&previous).unwrap(), b"previous backup");
    assert!(!pending.exists());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);

    // That backup is someone's: the board of now gets another one.
    file.apply("", &start, &changes).unwrap();
    assert_eq!(file.backup(), pending);
    assert_eq!(fs::read(file.backup()).unwrap(), bytes);
    assert!(fs::read(dir.join("board.PcbDoc.bak")).unwrap() == b"previous backup");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
}

/// AT-ED-5.7
#[test]
fn edits_in_a_row_keep_the_board_from_before_the_first() {
    use std::fs;

    let dir = fixture::Fixture::new();
    let path = dir.join("board.PcbDoc");
    fs::write(&path, sample()).unwrap();
    let via = |x: f64| Change::AddVia {
        position: Point::from_mm(x, 5.0),
        diameter: 600_000,
        drill: 300_000,
        span: LayerSpan::THROUGH,
        net: None,
        finish: None,
    };
    // Each edit comes from a target of its own, as from the calls of an agent.
    let edit = |x: f64| {
        let mut file = BoardFile::new(&path);
        let before = file.backup();
        let start = file.read().unwrap();
        file.apply("", &start, &[via(x)]).unwrap();
        assert_eq!(file.backup(), before);
        before
    };
    let first = dir.join("board.PcbDoc.bak");
    for x in [5.0, 7.0, 9.0] {
        assert_eq!(edit(x), first);
        assert_eq!(fs::read(&first).unwrap(), sample());
    }
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);

    // The user goes on from there, and that version is kept as well.
    let by_user = change_board("board.PcbDoc", &fs::read(&path).unwrap(), &[via(11.0)]);
    let by_user = by_user.unwrap().bytes;
    fs::write(&path, &by_user).unwrap();
    let second = dir.join("board.PcbDoc.2.bak");
    for x in [13.0, 15.0] {
        assert_eq!(edit(x), second);
        assert_eq!(fs::read(&second).unwrap(), by_user);
    }
    assert_eq!(fs::read(&first).unwrap(), sample());

    // Back to the first version: it has its backup already.
    fs::copy(&first, &path).unwrap();
    assert_eq!(edit(5.0), first);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
}

/// AT-ED-1.7
#[test]
fn changes_that_the_file_cannot_take_are_named() {
    let dir = fixture::Fixture::new();
    let path = dir.join("board.PcbDoc");
    // The dielectric of the sample becomes a third copper layer.
    let layers = stream(&sample(), "Board6");
    let at = b"V9_STACK_LAYER4_LAYERID=17039361";
    let at = layers.windows(at.len()).position(|w| w == at).unwrap() + at.len();
    let mut three = layers;
    three[at - 8..at].copy_from_slice(b"16777218");
    std::fs::write(&path, with_stream(&sample(), "Board6", &three)).unwrap();

    let mut file = BoardFile::new(&path);
    let start = file.read().unwrap();
    let board = &start.board;
    let blind = Change::AddVia {
        position: Point::from_mm(10.0, 5.5),
        diameter: 600_000,
        drill: 300_000,
        span: LayerSpan {
            from: Layer::TOP_COPPER,
            to: Layer::Copper(1),
        },
        net: Some(board.nets[0].name.clone()),
        finish: None,
    };
    let move_part = |index: usize, position: Point| Change::MoveComponent {
        id: start.ids.components[index].clone().unwrap(),
        position,
        rotation: board.components[index].rotation,
    };
    let near = move_part(0, board.components[0].position + Point::from_mm(1.0, 0.0));
    let far = move_part(1, Point::from_mm(7000.0, 0.0));
    let changes = [blind, near, far];
    let via = format!("via of {} at (10, 5.5) mm: ", board.nets[0].name);
    let part = format!("{}: ", board.components[1].designator);

    let refused = file.unsupported(&start, &changes);
    let [(0, first), (2, second)] = &refused[..] else {
        panic!("{refused:?}");
    };
    assert!(first.starts_with(&via) && first.contains("no via between these layers"));
    assert!(second.starts_with(&part) && second.contains("5.4 m"));

    // All of them together say the same, and the rest can be made.
    let error = file.apply("", &start, &changes).unwrap_err();
    let ecad_edit::ApplyError::Failed(error) = error else {
        panic!("{error:?}");
    };
    assert_eq!(error.to_string(), format!("{first}; {second}"));
    assert_eq!(file.unsupported(&start, &changes[1..2]), []);

    // A whole round leaves them out by itself, and its preview says so first.
    let (first, second) = (first.clone(), second.clone());
    let options = Options::default();
    let none = |_: &Snapshot, _: &[ecad_edit::Conflict]| Vec::new();
    let preview = ecad_edit::preview(&mut file, &start, changes.to_vec(), &options, none).unwrap();
    let report = run(&mut file, &start, changes.to_vec(), &options, none).unwrap();
    assert_eq!(preview.applied, changes[1..2]);
    assert_eq!(report.applied, preview.applied);
    assert_eq!(report.conflicts, preview.conflicts);
    let mut reasons: Vec<String> = report
        .conflicts
        .iter()
        .map(|c| c.reason.to_string())
        .collect();
    reasons.sort();
    let mut expected = [first, second];
    expected.sort();
    assert_eq!(reasons, expected);
    assert_eq!(report.changed_after, []);
    assert_eq!(report.board, Some(BoardFile::new(&path).read().unwrap()));
}

/// AT-ED-5.2. Never overwrite or clean up another editor's staging file.
#[test]
fn another_save_is_left_alone() {
    use std::fs;

    let dir = fixture::Fixture::new();
    let path = dir.join("board.PcbDoc");
    let bytes = sample();
    fs::write(&path, &bytes).unwrap();
    let mut file = BoardFile::new(&path);
    let start = file.read().unwrap();
    let staged = dir.join("board.PcbDoc.editing");
    fs::write(&staged, b"other save").unwrap();
    let error = file.apply("", &start, &reroute(&start)).unwrap_err();
    assert!(
        matches!(&error, ecad_edit::ApplyError::Failed(e @ EditError::Busy { staging })
            if *staging == staged && e.to_string().contains("board.PcbDoc.editing"))
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(staged).unwrap(), b"other save");
    assert!(!file.backup().exists());
}

fn stream(bytes: &[u8], name: &str) -> Vec<u8> {
    let path = PathBuf::from(format!("/{name}/Data"));
    let found = streams(bytes).into_iter().find(|(p, _)| *p == path);
    found.unwrap().1
}

fn with_stream(bytes: &[u8], name: &str, data: &[u8]) -> Vec<u8> {
    let mut cf = cfb::CompoundFile::open(std::io::Cursor::new(bytes.to_vec())).unwrap();
    let mut stream = cf.create_stream(format!("/{name}/Data")).unwrap();
    stream.write_all(data).unwrap();
    drop(stream);
    cf.flush().unwrap();
    cf.into_inner().into_inner()
}

fn some_via() -> Change {
    Change::AddVia {
        position: Point::ZERO,
        diameter: 600_000,
        drill: 300_000,
        span: LayerSpan::THROUGH,
        net: None,
        finish: None,
    }
}

fn dimension(prefix: u16, properties: &str) -> Vec<u8> {
    let mut record = prefix.to_le_bytes().to_vec();
    record.extend_from_slice(&((properties.len() + 1) as u32).to_le_bytes());
    record.extend_from_slice(properties.as_bytes());
    record.push(0);
    record
}

/// AT-ED-2.8. A dimension can reference a mechanical track after removable copper.
/// Its ordinal can even shrink from two digits to one, moving the next record.
#[test]
fn dimension_anchors_follow_tracks_and_vias_by_stream_ordinal() {
    let data = |graphic: usize, line: usize, via: usize| {
        [
            dimension(5, &format!("|REFERENCE0PRIM={graphic}|REFERENCE0OBJECTID=4|REFERENCE0OBJECTSTRING=Track|REFERENCE0POINTX=40mil|REFERENCE0ANCHOR=2|REFERENCE1PRIM=1|REFERENCE1OBJECTID=2|REFERENCE1OBJECTSTRING=Pad|")),
            dimension(1, &format!("|REFERENCE0PRIM={line}|REFERENCE0OBJECTID=4|REFERENCE1PRIM={via}|REFERENCE1OBJECTID=3|REFERENCE1OBJECTSTRING=Via|")),
            dimension(1, "|REFERENCE0PRIM=-1|REFERENCE0OBJECTID=-1|REFERENCE0OBJECTSTRING=NoObject|REFERENCE1PRIM=0|REFERENCE1OBJECTID=1|REFERENCE1OBJECTSTRING=Arc|"),
        ].concat()
    };
    let input = with_stream(&sample(), "Dimensions6", &data(10, 18, 1));
    let changes = [
        Change::RemoveTrack {
            id: "track:6".to_owned(),
        },
        Change::RemoveTrack {
            id: "track:7".to_owned(),
        },
        Change::RemoveVia {
            id: "via:0".to_owned(),
        },
    ];
    let edited = change_board("t", &input, &changes).unwrap();
    assert_eq!(stream(&edited.bytes, "Dimensions6"), data(8, 16, 0));
    let current = read_board("t", &edited.bytes).unwrap();
    assert!(
        !current
            .ids
            .tracks
            .iter()
            .flatten()
            .any(|id| id == "track:16")
    );
    assert_eq!(current.ids.vias, [None]);
    for change in [
        Change::RemoveVia {
            id: "via:0".to_owned(),
        },
        Change::RemoveTrack {
            id: "track:16".to_owned(),
        },
    ] {
        assert!(matches!(
            change_board("t", &edited.bytes, &[change]),
            Err(EditError::Unsupported(_))
        ));
    }
}

/// AT-ED-1.5. The two-byte prefix belongs to every dimension and coordinate, not just the first.
#[test]
fn dimension_and_coordinate_owners_are_not_moved() {
    let bytes = sample();
    let start = read_board("t", &bytes).unwrap();
    let index = start
        .ids
        .components
        .iter()
        .position(Option::is_some)
        .unwrap();
    let data = [
        dimension(5, "|COMPONENT=-1|"),
        dimension(1, &format!("|COMPONENT={index}|")),
    ]
    .concat();
    for name in ["Dimensions6", "Coordinates6"] {
        let input = with_stream(&bytes, name, &data);
        let after = read_board("t", &input).unwrap();
        assert_eq!(after.ids.components[index], None);
    }
}

#[test]
fn a_board_dimension_can_anchor_a_components_pad() {
    let bytes = sample();
    let start = read_board("t", &bytes).unwrap();
    let (index, owner) = start
        .board
        .pads
        .iter()
        .enumerate()
        .find_map(|(index, pad)| {
            let owner = pad.component?;
            start.ids.components[owner]
                .is_some()
                .then_some((index, owner))
        })
        .unwrap();
    let data = dimension(
        1,
        &format!(
            "|COMPONENT=-1|REFERENCE0PRIM={index}|REFERENCE0OBJECTID=2|REFERENCE0OBJECTSTRING=Pad|"
        ),
    );
    let input = with_stream(&bytes, "Dimensions6", &data);
    let after = read_board("t", &input).unwrap();
    let mut expected = start.ids.components;
    expected[owner] = None;
    assert_eq!(after.ids.components, expected);
}

#[test]
fn unsafe_dimension_references_stop_removal() {
    let remove = Change::RemoveTrack {
        id: "track:6".to_owned(),
    };
    for data in [
        dimension(1, "|REFERENCE1PRIM=19|REFERENCE1OBJECTID=4|"),
        dimension(
            1,
            "|REFERENCE1PRIM=9|REFERENCE1OBJECTID=4|REFERENCE1OBJECTSTRING=Via|",
        ),
        dimension(1, "|REFERENCE1PRIM=9|REFERENCE1OBJECTID=4|")[..8].to_vec(),
    ] {
        let input = with_stream(&sample(), "Dimensions6", &data);
        assert!(matches!(
            change_board("t", &input, std::slice::from_ref(&remove)),
            Err(EditError::Damaged(what)) if what == "Dimensions6"
        ));
    }
}

fn guid_row(tag: u32, index: u32, byte: u8) -> [u8; 24] {
    let mut row = [byte; 24];
    row[..4].copy_from_slice(&tag.to_le_bytes());
    row[4..8].copy_from_slice(&index.to_le_bytes());
    row
}

fn with_guids(count: u32, data: &[u8]) -> Vec<u8> {
    let mut cf = cfb::CompoundFile::open(std::io::Cursor::new(sample())).unwrap();
    cf.create_storage("/PrimitiveGuids").unwrap();
    cf.create_stream("/PrimitiveGuids/Header")
        .unwrap()
        .write_all(&count.to_le_bytes())
        .unwrap();
    cf.create_stream("/PrimitiveGuids/Data")
        .unwrap()
        .write_all(data)
        .unwrap();
    cf.flush().unwrap();
    cf.into_inner().into_inner()
}

fn guid_rows(bytes: &[u8]) -> Vec<[u8; 24]> {
    let data = stream(bytes, "PrimitiveGuids");
    let (rows, tail) = data.as_chunks::<24>();
    assert_eq!(tail, &[] as &[u8]);
    let mut cf = cfb::CompoundFile::open(std::io::Cursor::new(bytes)).unwrap();
    let mut header = Vec::new();
    cf.open_stream("/PrimitiveGuids/Header")
        .unwrap()
        .read_to_end(&mut header)
        .unwrap();
    assert_eq!(header, (rows.len() as u32).to_le_bytes());
    rows.to_vec()
}

/// AT-ED-2.7. The ordinal counts all records, including non-routing graphics.
/// Keep sparse entries in file order and preserve shared IDs of the two region streams.
#[test]
fn copper_guids_follow_their_owners_across_batches() {
    let rows = [
        guid_row(0x0F03, 1, 10),
        guid_row(0x0D01, 0, 11),
        guid_row(0x0F03, 0, 12),
        guid_row(0x1004, 18, 13),
        guid_row(0x1359, 0, 14),
        guid_row(0x1004, 6, 15),
        guid_row(0x1459, 0, 14),
    ];
    let bytes = with_guids(rows.len() as u32, rows.as_flattened());
    let mut changes = reroute(&read_board("t", &bytes).unwrap());
    changes.push(Change::RemoveVia {
        id: "via:0".to_owned(),
    });
    let edited = change_board("t", &bytes, &changes).unwrap();
    assert_eq!(edited.added, ["via:1", "track:18", "arc:1"]);
    let after = guid_rows(&edited.bytes);
    let kept = [
        guid_row(0x0F03, 0, 10),
        rows[1],
        guid_row(0x1004, 17, 13),
        rows[4],
        rows[6],
    ];
    assert_eq!(&after[..5], &kept);
    assert_eq!(after.len(), 8);
    let mut used: BTreeSet<_> = rows.iter().map(|r| &r[8..]).collect();
    for (tag, index) in [(0x0F03, 1), (0x1004, 18), (0x0D01, 1)] {
        let key = guid_row(tag, index, 0);
        let row = after.iter().find(|r| r[..8] == key[..8]).unwrap();
        assert!(used.insert(&row[8..]));
        assert_eq!((row[15] >> 4, row[16] >> 6), (4, 2));
    }
    let remove = [
        Change::RemoveVia {
            id: "via:1".to_owned(),
        },
        Change::RemoveTrack {
            id: "track:18".to_owned(),
        },
        Change::RemoveTrack {
            id: "arc:1".to_owned(),
        },
    ];
    let undone = change_board("t", &edited.bytes, &remove).unwrap();
    assert_eq!(guid_rows(&undone.bytes), kept);
}

/// AT-ED-2.7. A replacement gets a new ID even if its index and the row count stay the same.
#[test]
fn new_guids_only_for_types_already_tracked() {
    let via = guid_row(0x0F03, 0, 20);
    let bytes = with_guids(1, &via);
    let mut changes = reroute(&read_board("t", &bytes).unwrap());
    changes.extend(["via:0", "via:1"].map(|id| Change::RemoveVia { id: id.to_owned() }));
    let edited = change_board("t", &bytes, &changes).unwrap();
    let after = guid_rows(&edited.bytes);
    assert_eq!(after.len(), 1);
    assert_eq!(&after[0][..8], &via[..8]);
    assert_ne!(after[0], via);
    let added = change_board("t", &edited.bytes, &[some_via(), some_via()]).unwrap();
    let more = guid_rows(&added.bytes);
    assert_eq!(more.len(), 3);
    assert_eq!(more[0], after[0]);
    assert_eq!(&more[1][..8], &guid_row(0x0F03, 1, 0)[..8]);
    assert_eq!(&more[2][..8], &guid_row(0x0F03, 2, 0)[..8]);
    assert_ne!(&more[1][8..], &more[2][8..]);
}

/// AT-ED-2.7. A new via must not occupy a stale entry, even if it would be in range after the edit.
#[test]
fn malformed_guid_tables_stop_the_edit() {
    let via = guid_row(0x0F03, 0, 21);
    for bad in [
        with_guids(1, &via[..23]),
        with_guids(2, &via),
        with_guids(1, &guid_row(0x0F03, 2, 22)),
        with_guids(2, &[via, guid_row(0x0F03, 0, 23)].concat()),
    ] {
        assert!(matches!(
            change_board("t", &bad, &[some_via()]),
            Err(EditError::Damaged(what)) if what == "PrimitiveGuids"
        ));
    }
}

/// AT-ED-2.7. The table is checked before publishing any other stream change or backup.
#[test]
fn a_bad_guid_count_leaves_the_original_file_alone() {
    let dir = fixture::Fixture::new();
    let path = dir.join("board.PcbDoc");
    let input = with_guids(2, &guid_row(0x0F03, 1, 30));
    std::fs::write(&path, &input).unwrap();
    let mut file = BoardFile::new(&path);
    let start = file.read().unwrap();
    assert!(file.apply("", &start, &reroute(&start)).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), input);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
}

fn net_record(fields: &str) -> Vec<u8> {
    let mut data = ((fields.len() + 1) as u32).to_le_bytes().to_vec();
    data.extend_from_slice(fields.as_bytes());
    data.push(0);
    data
}

fn via_on(name: &str) -> Change {
    let mut via = some_via();
    if let Change::AddVia { net, .. } = &mut via {
        *net = Some(name.to_owned());
    }
    via
}

/// A board whose list of via types has a filled and capped one.
fn with_a_via_type() -> Vec<u8> {
    let kind = net_record("|STRUCTURETYPE=12|FEATURESCOUNT=0|");
    let mut cf = cfb::CompoundFile::open(std::io::Cursor::new(sample())).unwrap();
    cf.create_storage_all("/ViaStructureManager").unwrap();
    for (name, data) in [("Header", &1_u32.to_le_bytes()[..]), ("Data", &kind)] {
        let mut stream = cf
            .create_stream(format!("/ViaStructureManager/{name}"))
            .unwrap();
        stream.write_all(data).unwrap();
    }
    cf.flush().unwrap();
    cf.into_inner().into_inner()
}

/// AT-ED-2.2, AT-ED-2.9
#[test]
fn a_removed_via_comes_back_with_its_mask_lands_and_filling() {
    let filled = ViaProtection::from_ipc4761(Ipc4761::VII, Side::Top);
    let mut bytes = with_a_via_type();
    // Older files have shorter records.
    let old = blocks(&stream(&bytes, "Vias6"));
    let mut short = Vec::new();
    for record in &old {
        short.push(3);
        short.extend_from_slice(&74_u32.to_le_bytes());
        short.extend_from_slice(&record[..74]);
    }
    let older = with_stream(&bytes, "Vias6", &short);
    let finish = |mask, protection, layer_diameters| ViaFinish {
        mask,
        protection,
        layer_diameters,
    };
    let open = |diameter| ViaMask::Open { diameter };
    let plain = ViaProtection::default();
    for finish in [
        finish([open(700_000), ViaMask::Covered], plain, vec![]),
        finish([ViaMask::Covered, open(900_000)], filled, vec![]),
        finish(
            [open(500_000); 2],
            filled,
            vec![(Layer::TOP_COPPER, 800_000), (Layer::BOTTOM_COPPER, 0)],
        ),
    ] {
        for input in [&bytes, &older] {
            let mut via = some_via();
            if let Change::AddVia { finish: own, .. } = &mut via {
                *own = Some(finish.clone());
            }
            let with = change_board("b.PcbDoc", input, &[via]).unwrap();
            assert!(
                !with
                    .diagnostics
                    .iter()
                    .any(|d| d.code.contains("protection")),
                "{:?}",
                with.diagnostics
            );
            let first = read_board("b.PcbDoc", &with.bytes).unwrap();
            let read = first.board.vias.last().unwrap();
            assert_eq!(read.protection, finish.protection);
            assert_near("mask", &read.mask, &finish.mask);
            assert_near("lands", &read.layer_diameters, &finish.layer_diameters);

            let gone = [Change::RemoveVia {
                id: with.added[0].clone(),
            }];
            let without = change_board("b.PcbDoc", &with.bytes, &gone).unwrap();
            let back = first.inverse(&gone, &[]).unwrap();
            let again = change_board("b.PcbDoc", &without.bytes, &back).unwrap();
            let again = read_board("b.PcbDoc", &again.bytes).unwrap();
            assert_eq!(again.board.vias, first.board.vias);
        }
    }

    // A filling that no type of the board has is told, and the via is there.
    bytes = sample();
    let mut via = some_via();
    if let Change::AddVia { finish: own, .. } = &mut via {
        *own = Some(finish([ViaMask::Covered; 2], filled, vec![]));
    }
    let out = change_board("b.PcbDoc", &bytes, &[via]).unwrap();
    let codes: Vec<_> = out.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert!(
        codes.contains(&"altium.pcb.via-protection-not-written"),
        "{codes:?}"
    );
}

/// AT-ED-2.6. The two Unicode names both reduce to the name of a third, distinct net.
#[test]
fn new_copper_uses_the_net_index_of_the_unicode_name() {
    let nets = [
        net_record("|UNICODE=EXISTS|NAME=?|UNICODE__NAME=945|"),
        net_record("|UNICODE=EXISTS|NAME=?|UNICODE__NAME=946|"),
        net_record("|NAME=?|"),
        net_record("|NAME=?|"),
    ]
    .concat();
    let input = with_stream(&sample(), "Nets6", &nets);
    let changes = [
        via_on("\u{03b2}"),
        Change::AddTrack {
            layer: Layer::TOP_COPPER,
            width: 200_000,
            shape: Shape::Line {
                start: Point::ZERO,
                end: Point::from_mm(1.0, 0.0),
            },
            net: Some("?".into()),
        },
    ];
    let out = change_board("nets.PcbDoc", &input, &changes).unwrap();
    let index = |stream_name| {
        let records = blocks(&stream(&out.bytes, stream_name));
        let last = records.last().unwrap();
        u16::from_le_bytes([last[3], last[4]])
    };
    assert_eq!(index("Vias6"), 1);
    assert_eq!(index("Tracks6"), 2);
    assert_eq!(stream(&out.bytes, "Nets6"), nets);
}

/// AT-ED-2.6. A 65536th record must never connect unassigned copper.
#[test]
fn the_no_net_index_stays_reserved() {
    let mut nets = vec![0; 4 * usize::from(u16::MAX)];
    nets.extend(net_record("|NAME=OutOfRange|"));
    let input = with_stream(&sample(), "Nets6", &nets);
    let change = change_board("nets.PcbDoc", &input, &[via_on("OutOfRange")]);
    assert!(matches!(change, Err(EditError::Unsupported(_))));
    let out = change_board("nets.PcbDoc", &input, &[some_via()]).unwrap();
    let read = read_board("nets.PcbDoc", &out.bytes).unwrap();
    assert_eq!(read.board.vias.last().unwrap().net, None);
}

/// AT-ED-1.3
#[test]
fn a_damaged_board_is_not_changed() {
    let bytes = sample();
    let start = read_board("simple.PcbDoc", &bytes).unwrap();
    let part = Change::MoveComponent {
        id: start.ids.components[0].clone().unwrap(),
        position: Point::ZERO,
        rotation: 0.0,
    };
    for name in ["Components6", "Nets6", "Tracks6", "Pads6"] {
        let data = stream(&bytes, name);
        let cut = with_stream(&bytes, name, &data[..data.len() - 20]);
        for change in [&part, &some_via()] {
            let result = change_board("simple.PcbDoc", &cut, std::slice::from_ref(change));
            assert!(
                matches!(&result, Err(EditError::Damaged(what)) if what == name),
                "{name}: {:?}",
                result.map(|c| c.diagnostics)
            );
        }
    }
}

/// AT-ED-1.6
#[test]
fn places_past_the_end_of_altiums_range_are_refused() {
    let bytes = sample();
    let start = read_board("simple.PcbDoc", &bytes).unwrap();
    let far = Point::from_mm(7000.0, 0.0);
    for change in [
        Change::MoveComponent {
            id: start.ids.components[0].clone().unwrap(),
            position: far,
            rotation: 0.0,
        },
        Change::AddTrack {
            layer: Layer::TOP_COPPER,
            width: 200_000,
            shape: Shape::Line {
                start: Point::ZERO,
                end: far,
            },
            net: None,
        },
        Change::AddTrack {
            layer: Layer::TOP_COPPER,
            width: 200_000,
            shape: Shape::Arc {
                center: Point::ZERO,
                radius: 1_000_000,
                start_angle: 0.0,
                sweep: 360.0,
            },
            net: None,
        },
    ] {
        let result = change_board("simple.PcbDoc", &bytes, std::slice::from_ref(&change));
        assert!(
            matches!(result, Err(EditError::Unsupported(_))),
            "{change:?}"
        );
    }
}

/// AT-ED-5.5
#[test]
fn a_printed_time_is_no_change() {
    let bytes = sample();
    // Every text becomes the time, in the block after that of its place.
    let data = stream(&bytes, "Texts6");
    let (mut texts, mut at) = (Vec::new(), 0);
    let end =
        |at: usize| at + 4 + u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
    while at < data.len() {
        let main = end(at + 1);
        texts.extend_from_slice(&data[at..main]);
        texts.extend_from_slice(&12_u32.to_le_bytes());
        texts.extend_from_slice(b"\x0b.Print_Time");
        at = end(main);
    }
    let bytes = with_stream(&bytes, "Texts6", &texts);
    let bytes = with_stream(&bytes, "WideStrings6", &[1, 0, 0, 0, 0]);
    let board = read_board("simple.PcbDoc", &bytes).unwrap().board;
    let printed = board.texts.iter().filter(|t| t.text.text == ".Print_Time");
    assert!(printed.count() > 0, "{:?}", board.texts);
}

/// AT-ED-5.2
#[cfg(unix)]
#[test]
fn a_link_stays_one_and_other_files_stay() {
    let dir = fixture::Fixture::new();
    std::fs::create_dir_all(dir.join("real")).unwrap();
    let (real, link) = (dir.join("real/board.PcbDoc"), dir.join("board.PcbDoc"));
    std::fs::write(&real, sample()).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    std::fs::write(dir.join("real/board.PcbDoc.new"), "mine").unwrap();
    let mut file = BoardFile::new(&link);
    let start = file.read().unwrap();
    file.apply("", &start, &[some_via()]).unwrap();
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_ne!(std::fs::read(&real).unwrap(), sample());
    assert_eq!(std::fs::read(file.backup()).unwrap(), sample());
    let mine = std::fs::read_to_string(dir.join("real/board.PcbDoc.new"));
    assert_eq!(mine.unwrap(), "mine");
    assert_eq!(std::fs::read_dir(dir.join("real")).unwrap().count(), 3);
    std::fs::remove_file(link).unwrap();
}

/// Removes one via of each finish and puts it back.
fn vias_come_back(name: &str, bytes: &[u8]) {
    let start = read_board(name, bytes).unwrap();
    let mut finishes = Vec::new();
    let mut gone = Vec::new();
    for (via, id) in start.board.vias.iter().zip(&start.ids.vias) {
        let finish = (ViaFinish::of(via), via.diameter, via.drill);
        if let Some(id) = id.clone().filter(|_| !finishes.contains(&finish)) {
            finishes.push(finish);
            gone.push(Change::RemoveVia { id });
        }
    }
    let without = change_board(name, bytes, &gone).unwrap();
    let back = start.inverse(&gone, &[]).unwrap();
    let back = change_board(name, &without.bytes, &back).unwrap();
    let back = read_board(name, &back.bytes).unwrap();
    let sorted = |board: &Board| {
        let mut vias = board.vias.clone();
        vias.sort_by_key(|v| (v.position.x, v.position.y, v.drill));
        vias
    };
    assert_items_near("vias", &sorted(&start.board), &sorted(&back.board));
}

/// Every board in the folder `ALTIUM_BOARDS`.
#[test]
#[ignore = "needs a folder with boards"]
fn boards() {
    let folder = std::env::var_os("ALTIUM_BOARDS").expect("ALTIUM_BOARDS names a folder");
    let files = std::fs::read_dir(folder)
        .unwrap()
        .map(|e| e.unwrap().path());
    let boards = files.filter(|p| {
        p.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("PcbDoc"))
    });
    // Each in a thread of its own, so that one failure does not hide the others.
    std::thread::scope(|scope| {
        for path in boards {
            scope.spawn(move || {
                let bytes = std::fs::read(&path).unwrap();
                let name = path.file_name().unwrap().to_string_lossy();
                let start = read_board(&name, &bytes).unwrap();
                let moved = move_all(&name, &bytes);
                let copper = some_track(&start).is_some();
                if copper {
                    change_copper(&name, &bytes);
                }
                vias_come_back(&name, &bytes);
                println!(
                    "{name}: {moved} of {} parts moved, copper changed: {copper}, {:?}",
                    start.board.components.len(),
                    start.rules
                );
            });
        }
    });
}

/// The blocks of a stream of tracks or vias.
fn blocks(data: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let length = u32::from_le_bytes(*rest[1..].first_chunk().unwrap()) as usize;
        out.push(rest[5..5 + length].to_vec());
        rest = &rest[5 + length..];
    }
    out
}

/// AT-ED-1.3. Losing a complete final record leaves a valid prefix of the stream.
#[test]
fn primitive_counts_detect_a_missing_whole_record() {
    let bytes = sample();
    let stack = read_board("t", &bytes).unwrap().board.stack();
    let vias = stream(&bytes, "Vias6");
    let first = 5 + blocks(&vias)[0].len();
    assert!(first < vias.len());
    for (name, remaining) in [
        ("Vias6", &vias[..first]),
        ("Tracks6", &[][..]),
        ("Arcs6", &[][..]),
        ("Pads6", &[][..]),
        ("Regions6", &[][..]),
        ("ShapeBasedRegions6", &[][..]),
    ] {
        let bad = with_stream(&bytes, name, remaining);
        assert!(matches!(
            change_board("t", &bad, &[some_via()]),
            Err(EditError::Damaged(what)) if what == name
        ));
        assert!(matches!(
            altium_tools::edit::change_stackup("t", &bad, &stack),
            Err(EditError::Damaged(what)) if what == name
        ));
    }
}

/// AT-ED-1.3. Every length fits the stream. A reader can skip bad geometry,
/// but the editor cannot treat the space it occupies as empty.
#[test]
fn copper_edits_require_the_right_record_and_complete_geometry() {
    let bytes = sample();
    let stack = read_board("t", &bytes).unwrap().board.stack();
    for (name, kind, minimum, other) in [
        ("Tracks6", 4, 33, "Arcs6"),
        ("Arcs6", 1, 45, "Vias6"),
        ("Vias6", 3, 31, "Tracks6"),
    ] {
        let original = stream(&bytes, name);
        let shortened = |length: usize| {
            let mut data = Vec::new();
            for block in blocks(&original) {
                data.push(kind);
                data.extend_from_slice(&(length as u32).to_le_bytes());
                data.extend_from_slice(&block[..length]);
            }
            with_stream(&bytes, name, &data)
        };
        change_board("t", &shortened(minimum), &[some_via()]).unwrap();
        let wrong_kind = with_stream(&bytes, name, &stream(&bytes, other));
        for bad in [shortened(minimum - 1), wrong_kind] {
            assert!(matches!(
                change_board("t", &bad, &[some_via()]),
                Err(EditError::Damaged(what)) if what == name
            ));
            assert!(matches!(
                altium_tools::edit::change_stackup("t", &bad, &stack),
                Err(EditError::Damaged(what)) if what == name
            ));
        }
    }
}

/// AT-ED-2.5
#[test]
fn new_records_are_as_long_as_those_of_the_file() {
    // Altium Designer Summer 09 wrote tracks of 41 bytes and vias of 203.
    let mut bytes = sample();
    for (name, kind, length) in [("Tracks6", 4, 41), ("Vias6", 3, 203)] {
        let mut old = Vec::new();
        for block in blocks(&stream(&bytes, name)) {
            old.push(kind);
            old.extend_from_slice(&u32::to_le_bytes(length));
            old.extend_from_slice(&block[..length as usize]);
        }
        bytes = with_stream(&bytes, name, &old);
    }
    let start = read_board("simple.PcbDoc", &bytes).unwrap();
    let track = Change::AddTrack {
        layer: Layer::TOP_COPPER,
        width: 254_000,
        shape: Shape::Line {
            start: Point::ZERO,
            end: Point::new(1_000_000, 0),
        },
        net: None,
    };
    let changed = change_board("simple.PcbDoc", &bytes, &[track, some_via()]).unwrap();
    for (name, length) in [("Tracks6", 41), ("Vias6", 203)] {
        let blocks = blocks(&stream(&changed.bytes, name));
        assert!(blocks.iter().all(|b| b.len() == length), "{name}");
    }
    let now = read_board("simple.PcbDoc", &changed.bytes).unwrap();
    let added = now.board.vias.last().unwrap();
    assert_eq!(now.board.vias.len(), start.board.vias.len() + 1);
    assert!((added.diameter - 600_000).abs() < 3);
    // The lands of all layers, as a newer Altium reads them.
    let vias = blocks(&stream(&changed.bytes, "Vias6"));
    let via = vias.last().unwrap();
    assert!(via[75..].chunks(4).all(|land| land == &via[21..25]));
}

/// AT-ED-5.2: a file that may not be written is told by its kind of error, and stays.
#[test]
fn a_read_only_board_stays() {
    use std::fs;

    let dir = fixture::Fixture::new();
    let path = dir.join("board.PcbDoc");
    fs::write(&path, sample()).unwrap();
    let writable = fs::metadata(&path).unwrap().permissions();
    let mut locked = writable.clone();
    locked.set_readonly(true);
    fs::set_permissions(&path, locked).unwrap();
    let mut file = BoardFile::new(&path);
    let start = file.read().unwrap();
    let error = file.apply("", &start, &reroute(&start)).unwrap_err();
    fs::set_permissions(&path, writable).unwrap();
    assert!(
        matches!(&error, ecad_edit::ApplyError::Failed(EditError::ReadOnly(p)) if *p == path),
        "{error:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), sample());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
}

/// AT-ED-5.9
#[test]
fn a_folder_with_its_own_versions_gets_no_backups() {
    let dir = fixture::Fixture::new();
    let path = dir.join("board.PcbDoc");
    std::fs::write(&path, sample()).unwrap();
    let mut file = BoardFile::new(&path).keep(Keep::Nothing);
    for _ in 0..2 {
        let start = file.read().unwrap();
        file.apply("", &start, &reroute(&start)).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }
    assert_ne!(std::fs::read(&path).unwrap(), sample());
}

/// AT-ED-5.11: a burst on a board in memory leaves out what the file cannot take and makes the rest.
#[test]
fn a_board_in_memory_takes_a_burst() {
    let mut board = BoardBytes::new("simple.PcbDoc", sample()).unwrap();
    let start = board.read().unwrap();
    assert_eq!(board.written(), None);
    let via = |net: Option<&str>| Change::AddVia {
        position: Point::from_mm(5.0, 5.0),
        diameter: 600_000,
        drill: 300_000,
        span: LayerSpan::THROUGH,
        net: net.map(str::to_owned),
        finish: Some(ViaFinish {
            protection: ViaProtection::from_ipc4761(Ipc4761::V, Side::Top),
            ..ViaFinish::default()
        }),
    };
    let changes = vec![via(None), via(Some("no such net"))];
    let options = Options::default();
    let report = run(&mut board, &start, changes, &options, |_, _| Vec::new()).unwrap();
    assert_eq!(report.applied.len(), 1, "{report:?}");
    assert_eq!(report.conflicts.len(), 1, "{report:?}");
    let codes = report.diagnostics.iter().map(|d| d.code.as_str());
    assert_eq!(
        codes.collect::<Vec<_>>(),
        [
            "altium.pcb.via-protection-not-written",
            "altium.pcb.pours-not-filled"
        ]
    );
    let now = read_board("simple.PcbDoc", board.bytes()).unwrap();
    assert_eq!(now.board.vias.len(), start.board.vias.len() + 1);
    assert_eq!(board.written(), Some(now));
    // A plan for the board as it was is refused.
    let late = board.apply("", &start, &[via(None)]);
    assert!(matches!(late, Err(ecad_edit::ApplyError::Changed)));
}

/// AT-ED-5.2: a host shows which file, and finds the cause.
#[test]
fn an_error_names_its_file_and_its_cause() {
    let missing = PathBuf::from("tests/samples/none.PcbDoc");
    let board = BoardFile::new(&missing).read().unwrap_err();
    let fields = change_fields_in_file(&missing, &[], Keep::Nothing).unwrap_err();
    for error in [board, fields] {
        assert!(error.to_string().contains("none.PcbDoc"), "{error}");
        let cause = std::error::Error::source(&error).unwrap();
        let cause = cause.downcast_ref::<std::io::Error>().unwrap();
        assert_eq!(cause.kind(), std::io::ErrorKind::NotFound);
    }
}
