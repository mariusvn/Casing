# Casing

What the programs of the mapping suite share, so that they look and behave alike: [rosm](https://github.com/mariusvn/ROSM)
(the map editor) and landleft (a private OSM server for geofiction).

| Crate | Content |
|---|---|
| `osm` | data model, `.osm` / `.osm.pbf` / GeoJSON files, edits with undo, search, validation; the running program's identity |
| `api` | client of the OSM API 0.6: login, download, upload, conflicts, notes |
| `i18n` | `tr!` and the French of these crates |
| `ui` | theme, icons, dialogs, start-up splash, map view and background imagery (egui 0.34) |

## Using it

```toml
[dependencies]
ui = { git = "https://github.com/mariusvn/Casing", rev = "<full commit hash>" }
```

Pin every crate to the same commit. `osm` has one feature, `josm-rules`, off by default: it adds JOSM's rules on
deprecated and wrong tags to the validation, and puts the program under the GPL.

First thing in `main`, say which program runs, and add its French texts:

```rust
osm::set_program(osm::Program { name: "rosm", version: VERSION, description: "OpenStreetMap editor" });
i18n::add_french(french::CATALOGS);
```

The name is also the keychain entry and the tile cache's folder: changing it later logs users out.

- **Look**: `ui::theme::apply(ctx)` and `egui_extras::install_image_loaders(ctx)` once, then `ui::dialog`,
  `ui::icons::icon!("save")` (files of `crates/ui/assets/icons`).
- **Splash**: `ui::splash_native::show` from eframe's `window_builder`, `ui::splash::show` at each frame while the card
  is up, `ui::splash_native::close` from the second frame on, splash or not. rosm's `splash.rs` is the example.
- **Translations**: a test of each program calls `i18n::check::assert_translated(crates_directory, french::CATALOGS)`.

## Changing it

Everything is written in English. A `tr!` string used here gets its French in `crates/i18n/src/fr/<area>.rs`
(`cargo test -p i18n` fails otherwise). No program's name, address or client id in these crates: they come from
`osm::program()` or a parameter. egui moves to a new version in all programs together.

To try a change in a program before pushing it, point that program at this folder in its `.cargo/config.toml`
(not committed):

```toml
[patch."https://github.com/mariusvn/Casing"]
api = { path = "../casing/crates/api" }
i18n = { path = "../casing/crates/i18n" }
osm = { path = "../casing/crates/osm" }
ui = { path = "../casing/crates/ui" }
```

This repository must stay in git's SHA-1 format: Cargo refuses SHA-256 repositories as dependencies.

## Licence

[MIT](LICENSE), except the files listed in [NOTICE](NOTICE): JOSM's tag rules, under the GPL, compiled only with the
`josm-rules` feature.
