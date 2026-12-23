//! The files of Altium Designer, by their names.

/// A kind of Altium file, known by the extension of its name.
///
/// ```
/// use altium_tools::FileKind;
///
/// assert_eq!(FileKind::of("Sheets/Frame.SCHDOT"), Some(FileKind::SheetTemplate));
/// assert_eq!(FileKind::of("Notes.txt"), None);
/// assert_eq!(FileKind::FootprintLibrary.extension(), "PcbLib");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum FileKind {
    /// `.PrjPcb`, a project.
    Project,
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
    pub const ALL: [Self; 8] = [
        Self::Project,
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

    /// The extension as Altium Designer writes it, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Project => "PrjPcb",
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
            Self::Project | Self::Annotation | Self::Harness => false,
        }
    }

    /// Whether the project reader opens such a document of a project.
    pub(crate) fn is_read_in_project(self) -> bool {
        match self {
            Self::Board | Self::Sheet | Self::SheetTemplate | Self::Annotation | Self::Harness => {
                true
            }
            Self::Project | Self::FootprintLibrary | Self::SymbolLibrary => false,
        }
    }
}
