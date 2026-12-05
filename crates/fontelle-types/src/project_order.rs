//! How the Projects tab lists the projects folder.

use serde::{Deserialize, Serialize};

/// How the projects list is sorted — the Projects tab's sort button.
///
/// > *"make a filter button next to the search bar in the projects tab that
/// > lets you change how its ordered (alphabetically, date created, date
/// > modified, etc.)"* (Ty, 2026-12-05)
///
/// Here rather than beside the library so the window, which may not depend
/// on the app, can name it, and the settings file can keep it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectOrder {
    /// Alphabetical, which is how you look something up.
    #[default]
    Name,
    /// Z to A.
    NameReversed,
    /// Last saved first, which is how you get back to what you were doing
    /// five minutes ago.
    Recent,
    ModifiedOldest,
    /// Last made first. Where the filesystem keeps no birth time, made is
    /// read as last saved.
    CreatedNewest,
    CreatedOldest,
}

impl ProjectOrder {
    /// Every order, as the menu lists them.
    pub const ALL: [ProjectOrder; 6] = [
        ProjectOrder::Name,
        ProjectOrder::NameReversed,
        ProjectOrder::Recent,
        ProjectOrder::ModifiedOldest,
        ProjectOrder::CreatedNewest,
        ProjectOrder::CreatedOldest,
    ];

    /// What its row on the menu says.
    pub fn label(self) -> &'static str {
        match self {
            ProjectOrder::Name => "Name, A to Z",
            ProjectOrder::NameReversed => "Name, Z to A",
            ProjectOrder::Recent => "Date modified, newest first",
            ProjectOrder::ModifiedOldest => "Date modified, oldest first",
            ProjectOrder::CreatedNewest => "Date created, newest first",
            ProjectOrder::CreatedOldest => "Date created, oldest first",
        }
    }
}
