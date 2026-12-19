//! P-31: while the TUI owns the alternate screen, raw writes to fd 2 (as macOS NSLog makes when a
//! desktop notification is posted) go to the log sink, not to the terminal.
//!
//! This file holds a single test, so its process-wide fd 2 swaps cannot race another test.
#![cfg(unix)]

use std::io::Read as _;

use muster_tui::stderr_redirect;

fn raw_stderr_write(bytes: &[u8]) {
    // Bypasses Rust's stderr buffering and libtest capture, like an Objective-C NSLog call.
    rustix::io::write(std::io::stderr(), bytes).expect("raw fd 2 write");
}

fn read(path: &std::path::Path) -> String {
    let mut s = String::new();
    std::fs::File::open(path)
        .and_then(|mut f| f.read_to_string(&mut s))
        .expect("read file");
    s
}

#[test]
fn p31_divert_sends_raw_fd2_writes_to_the_sink_and_restore_brings_the_terminal_back() {
    let dir = tempfile::tempdir().unwrap();
    let terminal = dir.path().join("terminal.txt");
    let sink = dir
        .path()
        .join("logs")
        .join(stderr_redirect::SINK_FILE_NAME);

    // Stand-in for the TTY: point fd 2 at a file for the duration of the test.
    let real = rustix::io::dup(std::io::stderr()).unwrap();
    let term_file = std::fs::File::create(&terminal).unwrap();
    rustix::stdio::dup2_stderr(&term_file).unwrap();

    raw_stderr_write(b"before\n");
    stderr_redirect::configure_sink(Some(&sink));
    let diverted = stderr_redirect::divert();
    let twice = stderr_redirect::divert();
    raw_stderr_write(b"muster[1] ApplePersistence=NO\n");
    let was_diverted = stderr_redirect::is_diverted();
    stderr_redirect::restore();
    stderr_redirect::restore();
    raw_stderr_write(b"after\n");

    rustix::stdio::dup2_stderr(&real).unwrap();
    stderr_redirect::configure_sink(None);

    assert!(diverted && twice && was_diverted);
    assert!(!stderr_redirect::is_diverted());
    assert_eq!(
        read(&terminal),
        "before\nafter\n",
        "nothing reached the screen"
    );
    assert_eq!(read(&sink), "muster[1] ApplePersistence=NO\n");
}
