//! Lists `assets/icons` in a function, so that `icon!("name")` works from any crate (a relative `include_bytes!`
//! would look in the caller's folder) and a wrong name does not compile.

use std::fmt::Write;

fn main() {
    println!("cargo:rerun-if-changed=assets/icons");
    let directory = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets/icons");
    let mut paths: Vec<_> = std::fs::read_dir(directory).unwrap().map(|entry| entry.unwrap().path()).collect();
    paths.sort();
    let mut code = String::from("pub const fn svg(name: &str) -> &'static [u8] {\n    match name.as_bytes() {\n");
    for path in paths.iter().filter(|path| path.extension().is_some_and(|extension| extension == "svg")) {
        writeln!(code, "        b{:?} => include_bytes!({path:?}),", path.file_stem().unwrap().to_str().unwrap()).unwrap();
    }
    code += "        _ => panic!(\"no such icon in casing's assets/icons\"),\n    }\n}\n";
    std::fs::write(std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("icons.rs"), code).unwrap();
}
