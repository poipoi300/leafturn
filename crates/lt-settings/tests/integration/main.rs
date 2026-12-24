//! Integration tests for `lt-settings`.

mod localized_catalog;
#[cfg(unix)]
mod lock_files;
mod native_reader_settings;
mod neeview_apply;
mod neeview_import;
mod reader_compat;
mod reader_resume_cases;
mod settings_catalog;
mod strip_overlap_slideshow;
