//! Pure reader model for books, page ordering, layout maths and command reduction.
//! Must not depend on IO, UI, codecs or unapproved external crates.

pub mod archive_budget;
pub mod archive_name;
pub mod atlas_budget;
pub mod book_setting;
pub mod effect;
pub mod frame;
pub mod geom;
pub mod locator;
pub mod loupe;
pub mod natural;
pub mod notice;
pub mod page_order;
pub mod pan_zoom;
pub mod pyramid;
pub mod read_guard;
pub mod reading;
pub mod residency;
pub mod slider;
pub mod slideshow;
pub mod spread;
pub mod stretch;
pub mod strip;
pub mod view_transform;
