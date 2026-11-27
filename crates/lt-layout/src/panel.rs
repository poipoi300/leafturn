//! The panels Leafturn docks, and their stable identities.
//!
//! Each kind has one [`PanelId`], written into layout files, so the ids here
//! must never change. The panels follow the side panels of NeeView 46.3
//! (`SidePanels/`), with the folder tree that NeeView draws inside its
//! bookshelf made a panel of its own, and the page view itself (NeeView's
//! main view) as the panel that fills a reader window's content area.

use crate::dock::PanelId;
use crate::window::Region;

/// What a docked panel shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PanelKind {
    /// The page view: NeeView's main view.
    Viewer,
    /// Folders and books: NeeView's bookshelf (`FolderPanel`).
    Bookshelf,
    /// The folder tree NeeView shows above its bookshelf.
    FolderTree,
    /// Bookmarks (`BookmarkPanel`).
    BookmarkList,
    /// Playlists (`PlaylistPanel`).
    Playlists,
    /// The open book's pages (`PageListPanel`).
    PageList,
    /// Recently opened books (`HistoryPanel`).
    History,
    /// EXIF, ICC profile and colour diagnostics of the page on screen
    /// (`FileInformationPanel`).
    FileInfo,
    /// The navigator: rotation, scale and a thumbnail of the view
    /// (`NavigatePanel`).
    Navigator,
}

impl PanelKind {
    /// Every kind, in the order a menu lists them.
    pub const ALL: [Self; 9] = [
        Self::Viewer,
        Self::Bookshelf,
        Self::FolderTree,
        Self::BookmarkList,
        Self::Playlists,
        Self::PageList,
        Self::History,
        Self::FileInfo,
        Self::Navigator,
    ];

    /// The identifier written into layout files.
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Bookshelf => "bookshelf",
            Self::FolderTree => "folder-tree",
            Self::BookmarkList => "bookmark-list",
            Self::Playlists => "playlists",
            Self::PageList => "page-list",
            Self::History => "history",
            Self::FileInfo => "file-info",
            Self::Navigator => "navigator",
        }
    }

    /// The kind's panel identity.
    pub fn id(self) -> PanelId {
        PanelId::new(self.id_str()).expect("built-in panel ids follow the identifier rules")
    }

    /// The kind a panel id stands for, if it is one of the built-in panels.
    pub fn of(id: &PanelId) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.id_str() == id.as_str())
    }

    /// The tab title.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Viewer => "Page view",
            Self::Bookshelf => "Bookshelf",
            Self::FolderTree => "Folder tree",
            Self::BookmarkList => "Bookmarks",
            Self::Playlists => "Playlists",
            Self::PageList => "Page list",
            Self::History => "History",
            Self::FileInfo => "File info",
            Self::Navigator => "Navigator",
        }
    }

    /// The binding scope the panel adds while it holds focus: `viewer` for
    /// the page view and `panel.<id>` for the others.
    pub fn scope(self) -> String {
        match self {
            Self::Viewer => "viewer".to_owned(),
            other => format!("panel.{}", other.id_str()),
        }
    }

    /// Where the panel goes when it is shown without a remembered place:
    /// NeeView 46.3's default docks put the bookshelf, page list and history
    /// on the left and the rest on the right.
    pub const fn home(self) -> Region {
        match self {
            Self::Viewer => Region::Center,
            Self::Bookshelf | Self::FolderTree | Self::PageList | Self::History => Region::Left,
            Self::BookmarkList | Self::Playlists | Self::FileInfo | Self::Navigator => {
                Region::Right
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn every_kind_has_a_unique_valid_id_that_maps_back_to_it() {
        let mut ids = BTreeSet::new();
        for kind in PanelKind::ALL {
            let id = kind.id();
            assert_eq!(id.as_str(), kind.id_str());
            assert!(ids.insert(kind.id_str()), "{kind:?}");
            assert_eq!(PanelKind::of(&id), Some(kind));
            assert!(!kind.title().is_empty());
        }
        assert_eq!(PanelKind::of(&PanelId::new("compare").unwrap()), None);
    }

    #[test]
    fn scopes_name_the_viewer_or_the_panel() {
        assert_eq!(PanelKind::Viewer.scope(), "viewer");
        assert_eq!(PanelKind::Bookshelf.scope(), "panel.bookshelf");
        assert_eq!(PanelKind::FileInfo.scope(), "panel.file-info");
    }

    #[test]
    fn homes_follow_neeviews_default_docks() {
        assert_eq!(PanelKind::Viewer.home(), Region::Center);
        for kind in [
            PanelKind::Bookshelf,
            PanelKind::FolderTree,
            PanelKind::PageList,
            PanelKind::History,
        ] {
            assert_eq!(kind.home(), Region::Left, "{kind:?}");
        }
        for kind in [
            PanelKind::BookmarkList,
            PanelKind::Playlists,
            PanelKind::FileInfo,
            PanelKind::Navigator,
        ] {
            assert_eq!(kind.home(), Region::Right, "{kind:?}");
        }
    }
}
