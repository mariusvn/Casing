//! French of the shared crates, one file per area of the code. Programs keep their own (`add_french`).

use crate::Entries;

mod api;
#[cfg(feature = "josm-rules")]
mod josm_rules;
mod osm_core;
mod osm_edit;
mod osm_validate;
mod ui;

pub const CATALOGS: &[Entries] = &[
    osm_core::ENTRIES,
    osm_edit::ENTRIES,
    osm_validate::ENTRIES,
    #[cfg(feature = "josm-rules")]
    josm_rules::ENTRIES,
    api::ENTRIES,
    ui::ENTRIES,
];
