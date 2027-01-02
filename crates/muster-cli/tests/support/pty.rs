//! A real terminal for tests of a question.

use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use muster_cli::output::shown_text;
use rustix::io::{FdFlags, fcntl_setfd};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

/// A terminal, what was written to it so far, and the end that the program gets.
pub struct Pty {
    keys: File,
    program: File,
    screen: Arc<Mutex<Vec<u8>>>,
}

impl Pty {
    pub fn open() -> Self {
        let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY;
        let keys = openpt(flags).unwrap();
        // With a copy of this end a program would never learn that a failed test is gone.
        fcntl_setfd(&keys, FdFlags::CLOEXEC).unwrap();
        grantpt(&keys).unwrap();
        unlockpt(&keys).unwrap();
        let name = ptsname(&keys, Vec::new()).unwrap();
        let program = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name.to_str().unwrap())
            .unwrap();
        let keys = File::from(keys);
        let screen: Arc<Mutex<Vec<u8>>> = Arc::default();
        let (mut from, to) = (keys.try_clone().unwrap(), Arc::clone(&screen));
        std::thread::spawn(move || {
            let mut buf = [0; 4096];
            while let Ok(n @ 1..) = from.read(&mut buf) {
                to.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        Self {
            keys,
            program,
            screen,
        }
    }

    pub fn press(&self, keys: &str) {
        (&self.keys).write_all(keys.as_bytes()).unwrap();
    }

    /// All that was written. It is decoded as a whole: one read can end inside a character.
    pub fn screen(&self) -> String {
        // A terminal whose queue is full can write the `\r` that it adds to a line break twice.
        String::from_utf8_lossy(&self.screen.lock().unwrap()).replace("\r\r\n", "\r\n")
    }

    pub fn shows(&self, text: &str) -> bool {
        self.screen().contains(text)
    }

    /// What is on the screen and does more than show text, such as the start of a sequence.
    pub fn raw_characters(&self) -> Vec<char> {
        let screen = self.screen();
        ('\0'..='\u{9f}')
            .chain(['\u{61c}', '\u{200e}', '\u{200f}'])
            .chain('\u{202a}'..='\u{202e}')
            .chain('\u{2060}'..='\u{206f}')
            .filter(|c| (c.is_control() || *c > '\u{9f}') && !matches!(c, '\r' | '\n'))
            .filter(|c| screen.contains(*c))
            .collect()
    }

    pub fn wait_for(&self, text: &str) {
        self.until(text, || self.shows(text));
    }

    pub fn until(&self, what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            // The terminal of the person who runs the tests must not act on it.
            let screen = shown_text(&self.screen());
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "{what}\n{screen}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Run `command` with this terminal and `stdin`, or the terminal too.
    pub fn start(&self, mut command: Command, stdin: Option<Stdio>) -> Child {
        let tty = || Stdio::from(self.program.try_clone().unwrap());
        command
            .stdin(stdin.unwrap_or_else(tty))
            .stdout(tty())
            .stderr(tty())
            .spawn()
            .unwrap()
    }

    pub fn end(&self, mut child: Child) {
        self.until("the end", || child.try_wait().unwrap().is_some());
    }
}
