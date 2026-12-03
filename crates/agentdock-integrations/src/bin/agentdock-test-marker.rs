//! Test helper (P5-1): creates an empty file at the path given as the first argument.
//! Never shipped; the integration tests use it to prove a program was (not) executed by git.

fn main() {
    if let Some(path) = std::env::args_os().nth(1) {
        let _ = std::fs::File::create(path);
    }
}
