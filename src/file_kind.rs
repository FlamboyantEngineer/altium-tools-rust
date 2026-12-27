//! The files of Altium Designer, by their names and by what is in them.

use crate::compound::Compound;

/// A kind of Altium file, known by the extension of its name ([`FileKind::of`]) or by what is in it
/// ([`FileKind::of_bytes`]).
///
/// ```
/// use altium_tools::FileKind;
///
/// assert_eq!(FileKind::of("Sheets/Frame.SCHDOT"), Some(FileKind::SheetTemplate));
/// assert_eq!(FileKind::of("Notes.txt"), None);
/// assert_eq!(FileKind::FootprintLibrary.extension(), "PcbLib");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum FileKind {
    /// `.PrjPcb`, a project.
    Project,
    /// `.LibPkg`, a list of the libraries that make up an integrated library
    /// ([`library_sources`](crate::project::library_sources)).
    LibraryPackage,
    /// `.PcbDoc`, a board.
    Board,
    /// `.SchDoc`, a schematic sheet.
    Sheet,
    /// `.SchDot`, a sheet template, in the format of a sheet.
    SheetTemplate,
    /// `.PcbLib`, a library of footprints.
    FootprintLibrary,
    /// `.SchLib`, a library of symbols.
    SymbolLibrary,
    /// `.Annotation`, the designators of the parts of repeated sheets.
    Annotation,
    /// `.Harness`, the signal harnesses of a sheet.
    Harness,
}

impl FileKind {
    /// Every kind.
    pub const ALL: [Self; 9] = [
        Self::Project,
        Self::LibraryPackage,
        Self::Board,
        Self::Sheet,
        Self::SheetTemplate,
        Self::FootprintLibrary,
        Self::SymbolLibrary,
        Self::Annotation,
        Self::Harness,
    ];

    /// The kind of the file at `path`, with `/` or `\` in it. The extension counts in any case.
    pub fn of(path: &str) -> Option<Self> {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let (_, extension) = name.rsplit_once('.')?;
        let mut all = Self::ALL.into_iter();
        all.find(|kind| kind.extension().eq_ignore_ascii_case(extension))
    }

    /// The kind of a file by what is in it, for bytes without a name or with one that says nothing.
    ///
    /// A sheet template looks like a sheet and is told as one. A board saved as ASCII is a [`FileKind::Board`],
    /// although it cannot be read. A library package looks like a project and is told as one. Signal harness files have no mark, so they are `None`.
    ///
    /// ```
    /// use altium_tools::FileKind;
    ///
    /// let bytes = std::fs::read("tests/samples/simple.SchLib")?;
    /// assert_eq!(FileKind::of_bytes(&bytes), Some(FileKind::SymbolLibrary));
    /// assert_eq!(FileKind::of_bytes(b"some text"), None);
    /// # Ok::<(), std::io::Error>(())
    /// ```
    pub fn of_bytes(bytes: &[u8]) -> Option<Self> {
        if let Ok(cf) = Compound::open(bytes) {
            return if cf.has("/Board6") {
                Some(Self::Board)
            } else if cf.has("/Library/Data") {
                Some(Self::FootprintLibrary)
            } else {
                crate::sch::kind_of_container(&cf)
            };
        }
        if crate::is_ascii_document(bytes) {
            return crate::sch::kind_of_text(bytes);
        }
        crate::project::kind_of_text(bytes)
    }

    /// The extension as Altium Designer writes it, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Project => "PrjPcb",
            Self::LibraryPackage => "LibPkg",
            Self::Board => "PcbDoc",
            Self::Sheet => "SchDoc",
            Self::SheetTemplate => "SchDot",
            Self::FootprintLibrary => "PcbLib",
            Self::SymbolLibrary => "SchLib",
            Self::Annotation => "Annotation",
            Self::Harness => "Harness",
        }
    }

    /// Whether [`read_any`](crate::read_any) reads such a file.
    pub fn is_design(self) -> bool {
        match self {
            Self::Board
            | Self::Sheet
            | Self::SheetTemplate
            | Self::FootprintLibrary
            | Self::SymbolLibrary => true,
            Self::Project | Self::LibraryPackage | Self::Annotation | Self::Harness => false,
        }
    }

    /// Whether the project reader opens such a document of a project.
    pub(crate) fn is_read_in_project(self) -> bool {
        match self {
            Self::Board | Self::Sheet | Self::SheetTemplate | Self::Annotation | Self::Harness => {
                true
            }
            Self::Project | Self::LibraryPackage | Self::FootprintLibrary | Self::SymbolLibrary => {
                false
            }
        }
    }
}
