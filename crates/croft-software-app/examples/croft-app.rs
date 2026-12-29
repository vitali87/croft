//! The program of croft's own window. An example and not a `[[bin]]`: `cargo
//! install --git` refuses a repository where two packages have binaries, and
//! that is how croft is installed from source.

fn main() -> anyhow::Result<()> {
    croft_software_app::run(std::env::args_os().skip(1).collect())
}
