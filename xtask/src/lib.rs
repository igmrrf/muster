//! Library half of `cargo xtask`: the local benchmark harness (`perf`), release packaging
//! (`dist`, `formula`) and the public-repo hygiene scan (`hygiene`). `main.rs` wires them to the
//! command line; the modules are a library so the `#[ignore]` benchmark in `tests/` can reuse them.

pub mod dist;
pub mod hygiene;
pub mod perf;
