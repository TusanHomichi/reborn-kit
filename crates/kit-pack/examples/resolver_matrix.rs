//! Prints the resolver scenario matrix as the markdown table kept in
//! `docs/DESIGN.md`.
//!
//! `cargo run -p kit-pack --example resolver_matrix`

#[path = "../tests/matrix/mod.rs"]
mod matrix;

fn main() {
    print!("{}", matrix::table());
}
