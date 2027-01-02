//! What a model, a provider or a workspace name writes is only text in the terminal.

use std::sync::mpsc::{Receiver, channel};

use super::pty::Pty;
use super::*;

/// The title of the window, the screen, the clipboard (ended in both ways), C1 controls, the
/// direction of the text, a line that is written over, and characters of several bytes.
const HOSTILE: &str = "x\u{1b}]2;OWNED\u{7}\u{1b}[2J\u{9b}2J\u{1b}]52;c;eA==\u{1b}\\\u{90}q\u{9c}\u{202e}\
                       \u{e9}\u{1f469}\u{200d}\u{1f4bb}good\rbad\r\nnext";
/// The same as it may be shown.
const SHOWN: &str = "x]2;OWNED[2J2J]52;c;eA==\\q\u{e9}\u{1f469}\u{200d}\u{1f4bb}goodbad\r\nnext";

/// A provider that answers one request with `status` and the parts of `body`. Before each part
/// that is `None` it waits for the test.
fn provider(status: &'static str, body: Vec<Option<String>>) -> (u16, std::sync::mpsc::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (go, wait): (_, Receiver<()>) = channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let (mut line, mut len) = (String::new(), 0);
        while reader.read_line(&mut line).unwrap_or(0) > 2 {
            if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                len = n.trim().parse().unwrap();
            }
            line.clear();
        }
        let _ = reader.read_exact(&mut vec![0; len]);
        let _ = write!(stream, "HTTP/1.1 {status}\r\nconnection: close\r\n\r\n");
        for part in body {
            match part {
                Some(text) => drop(stream.write_all(text.as_bytes())),
                None => drop(wait.recv()),
            }
        }
    });
    (port, go)
}

/// One piece of a streamed answer.
fn piece(text: &str) -> Option<String> {
    let delta = serde_json::json!({ "choices": [{ "index": 0, "delta": { "content": text } }] });
    Some(format!("data: {delta}\n\n"))
}

fn end() -> Option<String> {
    let last = r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#;
    Some(format!("data: {last}\n\ndata: [DONE]\n\n"))
}

/// A sandbox in which the consent is given.
fn allowed(port: u16) -> Sandbox {
    let sb = Sandbox::new(port);
    seed(&sb);
    grant(&sb);
    sb
}

#[test]
fn a_streamed_answer_is_only_text_wherever_it_is_split() {
    let splits = (0..=HOSTILE.len()).filter(|i| HOSTILE.is_char_boundary(*i));
    let mut body: Vec<_> = splits
        .flat_map(|i| [&HOSTILE[..i], &HOSTILE[i..], "\n"].map(piece))
        .collect();
    let copies = body.len() / 3 + 1;
    body.extend(HOSTILE.chars().map(|c| piece(&c.to_string())));
    body.extend([piece("\nLAST"), end()]);
    let sb = allowed(provider("200 OK", body).0);
    let pty = Pty::open();
    pty.end(pty.start(sb.cmd(&["summary"]), None));
    pty.wait_for("LAST");
    let expected = format!("{SHOWN}\r\n").repeat(copies) + "LAST";
    assert!(pty.shows(&expected));
    assert_eq!(pty.raw_characters(), [' '; 0]);
}

/// Nothing is kept back: not the text before and after the start of a sequence, and not when many
/// of them never end.
#[test]
fn text_is_shown_at_once_beside_unfinished_sequences() {
    let start = "\u{1b}]52;c;";
    let mut body = vec![piece("Begin "), None, piece(&format!("{start}more")), None];
    body.extend((0..2000).map(|_| piece(&"\u{1b}]\u{90}".repeat(50))));
    body.extend([piece(" still here"), None, piece("\u{1b}"), end()]);
    let (port, go) = provider("200 OK", body);
    let sb = allowed(port);
    let pty = Pty::open();
    let child = pty.start(sb.cmd(&["summary"]), None);
    for text in ["Begin ", "Begin ]52;c;more", "] still here"] {
        pty.wait_for(text);
        go.send(()).unwrap();
    }
    pty.end(child);
    pty.wait_for("fixture-model");
    assert_eq!(pty.raw_characters(), [' '; 0]);
}

#[test]
fn the_error_of_a_provider_is_only_text() {
    let error = serde_json::json!({ "error": { "message": HOSTILE } }).to_string();
    let sb = allowed(provider("400 Bad Request", vec![Some(error)]).0);
    let pty = Pty::open();
    pty.end(pty.start(sb.cmd(&["summary"]), None));
    pty.wait_for("showing the template");
    assert!(pty.shows("AI request failed (HTTP 400 Bad Request: x]2;OWNED"));
    assert_eq!(pty.raw_characters(), [' '; 0]);
}

#[test]
fn names_above_the_consent_question_are_only_text() {
    let sb = Sandbox::new(9);
    seed(&sb);
    let hostile = HOSTILE.replace('\n', " ");
    let config = sb.root.join("config/muster/config.toml");
    let address = fs::read_to_string(&config)
        .unwrap()
        .replace(":9/v1", r":9/v\u001b]2;X\u0007\u202e1");
    fs::write(&config, address).unwrap();
    let store = sb.store();
    let rename = "UPDATE workspaces SET name = slug || ?1";
    store.connection().execute(rename, [&hostile]).unwrap();
    // The consent from before covers no workspace, so the headline names the new one.
    AiRepo::grant_consent(store.connection(), "fixture", &[], Timestamp::now()).unwrap();
    drop(store);
    for args in [["summary", "--weekly"]] {
        let pty = Pty::open();
        let child = pty.start(sb.cmd(&args), None);
        pty.wait_for("Send? [y/N] ");
        pty.press("n\n");
        pty.end(child);
        pty.wait_for("nothing");
        for line in [
            "enabled for personalx]2;",
            "Included: personalx]2;",
            "to fixture (http://127.0.0.1:9/v]2;X1).",
            "Excluded (local only): acmex]2;",
        ] {
            assert!(pty.shows(line), "{args:?} {line}");
        }
        assert_eq!(pty.raw_characters(), [' '; 0], "{args:?}");

        let err = String::from_utf8(sb.run(&args).stderr).unwrap();
        assert!(err.contains("enabled for personalx]2;"), "{err:?}");
        let raw = |c: char| (c.is_control() && c != '\n') || c == '\u{202e}';
        assert!(!err.contains(raw), "{err:?}");
    }
}

/// An error quotes what was not found.
#[test]
fn an_error_of_a_command_is_only_text() {
    let sb = Sandbox::new(9);
    let pty = Pty::open();
    pty.end(pty.start(sb.cmd(&["category", "rm", HOSTILE]), None));
    pty.wait_for("next");
    assert!(pty.shows(SHOWN));
    assert_eq!(pty.raw_characters(), [' '; 0]);
}

/// Characters that JSON does not escape by itself: the clipboard and the screen in C1 controls,
/// DEL, changes of the direction. And some that are only text.
const TITLE: &str = "a\u{9d}52;c;eA==\u{9c}\u{9b}2J\u{7f}\u{202e}b\u{200f}\u{61c}\u{2066}\
                     \u{e9}\u{5e9}\u{1f469}\u{200d}\u{1f4bb}\"\\u009d";
const ESCAPED: &str = "a\\u009d52;c;eA==\\u009c\\u009b2J\\u007f\\u202eb\\u200f\\u061c\\u2066\
                       \u{e9}\u{5e9}\u{1f469}\u{200d}\u{1f4bb}\\\"\\\\u009d";

/// The same value reaches a terminal and a pipe, and only the pipe gets the characters as they
/// are. All commands and errors go the same way.
#[test]
fn json_in_a_terminal_is_the_same_value_without_control_characters() {
    let sb = Sandbox::new(9);
    assert_eq!(sb.run(&["add", "x"]).status.code(), Some(0));
    let rename = "UPDATE tasks SET title = ?1";
    sb.store().connection().execute(rename, [TITLE]).unwrap();
    // The parser of the command line leaves DEL out of its messages by itself.
    let (word, escaped) = (TITLE.replace('\u{7f}', ""), ESCAPED.replace("\\u007f", ""));
    for (args, title, escaped, code) in [
        (&["ls", "--json"][..], TITLE, ESCAPED, 0),
        (&["category", "rm", TITLE, "--json"], TITLE, ESCAPED, 1),
        (&["--json", &word], &word, &escaped, 1),
    ] {
        let piped = sb.cmd(args).output().unwrap();
        assert_eq!(piped.status.code(), Some(code), "{args:?}");
        let piped = String::from_utf8(piped.stdout).unwrap();
        assert!(
            piped.contains(&title.replace('\\', "\\\\").replace('"', "\\\"")),
            "{piped:?}"
        );

        let pty = Pty::open();
        pty.end(pty.start(sb.cmd(args), None));
        let json = || serde_json::from_str::<Value>(&pty.screen()).ok();
        pty.until("the JSON", || json().is_some());
        assert_eq!(json(), serde_json::from_str(&piped).ok(), "{args:?}");
        assert!(pty.shows(escaped), "{args:?}");
        assert_eq!(pty.raw_characters(), [' '; 0], "{args:?}");
    }
}

#[test]
fn the_name_of_the_key_variable_is_only_text() {
    let sb = Sandbox::new(9);
    let config = sb.root.join("config/muster/config.toml");
    let named = fs::read_to_string(&config)
        .unwrap()
        .replace("FIXTURE_AI_KEY", r"K\u001b]2;X\u0007\u009b2J\u202e\nFAKE");
    fs::write(&config, named).unwrap();
    let pty = Pty::open();
    let child = pty.start(sb.cmd(&["auth", "ai", "fixture"]), None);
    pty.wait_for("(input hidden), then press Enter: ");
    pty.press("\n");
    pty.end(child);
    assert!(pty.shows("API key (K]2;X2J FAKE) (input hidden)"));
    assert_eq!(pty.raw_characters(), [' '; 0]);
}
