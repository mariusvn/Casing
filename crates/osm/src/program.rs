//! The program these crates run in. Its name and version go into saved files, uploads, the User-Agent of
//! requests, the system keychain, the tile cache's folder and the start-up splash.

use std::sync::OnceLock;

#[derive(Clone, Copy, Debug)]
pub struct Program {
    pub name: &'static str,
    pub version: &'static str,
    /// In English ("OpenStreetMap editor"); shown translated, from the program's own French catalog.
    pub description: &'static str,
}

impl Program {
    /// Tile servers ask for a client they can identify.
    pub fn user_agent(self) -> String {
        format!("{}/{} ({})", self.name, self.version, self.description)
    }
}

static PROGRAM: OnceLock<Program> = OnceLock::new();

/// Call it first thing in `main`: only the first call has an effect.
pub fn set_program(program: Program) {
    let _ = PROGRAM.set(program);
}

/// Tests run without a program: they get this library's name.
pub fn program() -> Program {
    PROGRAM.get().copied().unwrap_or(Program { name: "casing", version: env!("CARGO_PKG_VERSION"), description: "map software library" })
}
