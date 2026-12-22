//! French of the shared crates, one file per area of the code. Programs keep their own (`add_french`).

use crate::Entries;

mod api;
mod osm_core;
mod osm_edit;
mod osm_validate;
mod ui;

pub const CATALOGS: &[Entries] = &[osm_core::ENTRIES, osm_edit::ENTRIES, osm_validate::ENTRIES, api::ENTRIES, ui::ENTRIES];
