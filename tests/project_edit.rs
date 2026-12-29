//! Adding documents to project files (AT-PRJ-1.6).

use altium_tools::project::{ProjectEditError, add_documents, library_sources, parse_prjpcb_bytes};

const MANIFEST: &str = "[Design]\r\nVersion=1.0\r\n[Document7]\r\nDocumentPath=Lib\\Ger\u{e4}te.SchLib\r\n[Document2]\r\nDocumentPath=Read me.txt\r\n";

fn wide(text: &str, mark: [u8; 2], word: impl Fn(u16) -> [u8; 2]) -> Vec<u8> {
    let mut out = mark.to_vec();
    out.extend(text.encode_utf16().flat_map(word));
    out
}

fn windows(text: &str) -> Vec<u8> {
    text.chars().map(|c| u8::try_from(c).unwrap()).collect()
}

/// AT-PRJ-1.6
#[test]
fn documents_are_added_in_the_encoding_of_the_file() {
    let marked = [b"\xef\xbb\xbf", MANIFEST.as_bytes()].concat();
    for bytes in [
        wide(MANIFEST, [0xff, 0xfe], u16::to_le_bytes),
        wide(MANIFEST, [0xfe, 0xff], u16::to_be_bytes),
        MANIFEST.as_bytes().to_vec(),
        marked,
        windows(MANIFEST),
        // Without a line end at the end.
        windows(MANIFEST.trim_end()),
    ] {
        let new = ["Verst\u{e4}rker.PcbLib", "sub/More.SchLib"];
        let added = add_documents(&bytes, &new).unwrap();
        assert!(added.starts_with(&bytes));
        assert_eq!(
            library_sources(&added),
            [
                "Lib\\Ger\u{e4}te.SchLib",
                "Verst\u{e4}rker.PcbLib",
                "sub\\More.SchLib"
            ]
        );
        assert_eq!(parse_prjpcb_bytes(&added).documents.len(), 4);
        let plain: Vec<u8> = added.iter().copied().filter(|b| *b != 0).collect();
        let has = |text: &str| plain.windows(text.len()).any(|w| w == text.as_bytes());
        assert!(has("[Document8]") && has("[Document9]"));
    }
}

/// AT-PRJ-1.6
#[test]
fn listed_documents_are_not_added_again() {
    let bytes = MANIFEST.as_bytes();
    let again = ["./lib/GER\u{c4}TE.schlib", "Read me.txt"];
    assert_eq!(add_documents(bytes, &again).unwrap(), bytes);
    let twice = add_documents(bytes, &["A.SchLib", "a.schlib"]).unwrap();
    assert_eq!(library_sources(&twice).len(), 2);
    let new = add_documents(b"", &["A.SchLib"]).unwrap();
    assert_eq!(new, b"[Document1]\r\nDocumentPath=A.SchLib\r\n");
}

/// AT-PRJ-1.6
#[test]
fn what_a_project_file_cannot_hold_is_refused() {
    for path in ["", " A.SchLib", "A.SchLib\r\n[Design]"] {
        let refused = add_documents(MANIFEST.as_bytes(), &[path]);
        assert_eq!(refused, Err(ProjectEditError::Path(path.to_owned())));
    }
    let greek = "\u{3a9}.SchLib";
    let refused = add_documents(&windows(MANIFEST), &[greek]);
    assert_eq!(refused, Err(ProjectEditError::Encoding(greek.to_owned())));
    let refused = add_documents(b"some notes", &["A.SchLib"]);
    assert_eq!(refused, Err(ProjectEditError::NotAProject));
    for number in ["4294967295", "4294967296", "99999999999999999999"] {
        let full = format!("[Document{number}]\r\nDocumentPath=A.SchLib\r\n");
        let bytes = full.as_bytes();
        assert_eq!(add_documents(bytes, &["A.SchLib"]).unwrap(), bytes);
        let refused = add_documents(bytes, &["B.SchLib"]);
        assert_eq!(refused, Err(ProjectEditError::TooMany));
    }
}
