//! Optional inline article images in the Feeds reader preview (SPEC §7.3).
//!
//! - **Detection** runs once at startup, after the alternate screen is entered (cleared again
//!   before the first paint, so a terminal that prints the query leaves nothing in the shell,
//!   R1T-1) and before the event loop reads stdin ([`probe_terminal_graphics`]), inside crossterm
//!   raw mode (so the pristine termios is what is
//!   restored at exit, even when the query times out); replies that arrive after the timeout are
//!   dropped from the key stream by [`ProbeReplyFilter`]. It is skipped (text fallback) when `[ui] images = false`,
//!   stdin/stdout are not terminals, `TERM=dumb`, inside tmux / GNU screen (passthrough is
//!   unreliable there, and probing would change the user's tmux options), or in Terminal.app
//!   (`TERM_PROGRAM=Apple_Terminal`, no graphics protocol). Otherwise
//!   `ratatui-image`'s stdio query asks for Kitty / Sixel / iTerm2 support with a short timeout
//!   ([`PROBE_TIMEOUT_MS`]); the query ends with a Device Status Report every terminal answers, so
//!   a terminal that ignores the graphics queries costs one round trip, and a silent one costs at
//!   most the timeout. Only a real graphics protocol enables images — the halfblocks fallback does
//!   not (it reads as noise in an article), so every other terminal keeps `[image: alt]`.
//! - **Loading** is lazy: only the opened article's images (at most [`MAX_IMAGES_PER_ARTICLE`])
//!   are fetched, by the background feed worker with a byte cap and a timeout, decoded with
//!   allocation limits and downscaled to [`MAX_DECODED_SIDE`]. Only one article's images are kept
//!   in memory; opening another article drops them.
//! - **Drawing**: the markdown renderer reserves rows under each `[image: alt]` caption once its
//!   image is decoded; [`draw_slots`] encodes the protocol once per size (cached) and draws it
//!   only when the whole image is inside the visible preview (scrolling never shows half an
//!   image).

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Cursor, IsTerminal as _};
use std::sync::Arc;
use std::time::Duration;

use image::{DynamicImage, ImageReader, Limits};
use ratatui::Frame;
use ratatui::layout::{Rect, Size};
use ratatui_image::picker::cap_parser::QueryStdioOptions;
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::protocol::Protocol;
use ratatui_image::{Image, Resize};

/// Images fetched per opened article.
pub const MAX_IMAGES_PER_ARTICLE: usize = 6;
/// Tallest inline image, in terminal rows.
pub const MAX_IMAGE_ROWS: u16 = 14;
/// Widest inline image, in terminal columns.
pub const MAX_IMAGE_COLS: u16 = 72;
/// Decoded images are downscaled so neither side exceeds this many pixels (bounded memory).
pub const MAX_DECODED_SIDE: u32 = 1024;
/// Reject images whose header declares a side larger than this (decompression bombs).
pub const MAX_SOURCE_SIDE: u32 = 8192;
/// Allocation cap for one decode.
pub const MAX_DECODE_ALLOC: u64 = 96 * 1024 * 1024;
/// Whole-request budget for one image (fetch; decoding is bounded by the limits above).
pub const IMAGE_LOAD_TIMEOUT: Duration = Duration::from_secs(10);
/// Graphics-capability query timeout at startup.
pub const PROBE_TIMEOUT_MS: i32 = 300;

/// Why the startup probe was skipped (the reader then uses the text fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeSkip {
    Disabled,
    NotATerminal,
    DumbTerminal,
    Multiplexer,
    /// A terminal known to have no graphics protocol (Terminal.app): querying it only costs a
    /// round trip, and it prints the Kitty query instead of answering it (R1T-1).
    NoGraphics,
}

/// Decide whether the terminal may be queried for graphics support. `env` reads an environment
/// variable (injectable for tests).
pub fn probe_gate(
    enabled: bool,
    stdin_tty: bool,
    stdout_tty: bool,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(), ProbeSkip> {
    if !enabled {
        return Err(ProbeSkip::Disabled);
    }
    if !stdin_tty || !stdout_tty {
        return Err(ProbeSkip::NotATerminal);
    }
    let term = env("TERM").unwrap_or_default();
    if term == "dumb" {
        return Err(ProbeSkip::DumbTerminal);
    }
    let set = |k: &str| env(k).is_some_and(|v| !v.is_empty());
    if set("TMUX")
        || set("STY")
        || term.starts_with("tmux")
        || term.starts_with("screen")
        || env("TERM_PROGRAM").is_some_and(|p| p == "tmux")
    {
        return Err(ProbeSkip::Multiplexer);
    }
    if env("TERM_PROGRAM").is_some_and(|p| p == "Apple_Terminal") {
        return Err(ProbeSkip::NoGraphics);
    }
    Ok(())
}

/// Keep a picker only when it found a real graphics protocol (not halfblocks).
#[must_use]
pub fn graphics_picker(picker: Picker) -> Option<Picker> {
    matches!(
        picker.protocol_type(),
        ProtocolType::Kitty | ProtocolType::Sixel | ProtocolType::Iterm2
    )
    .then_some(picker)
}

/// What the startup probe did: the picker (only for a real graphics protocol) and whether the
/// terminal was actually queried (then late replies may still arrive; see [`ProbeReplyFilter`]).
#[derive(Debug, Default)]
pub struct GraphicsProbe {
    pub picker: Option<Picker>,
    pub queried: bool,
}

/// Run `query` only after `enter_raw` succeeded. `enter_raw` must save the pristine terminal
/// state for the later restore (crossterm's `enable_raw_mode` does, and is idempotent), so a query
/// that bails out without restoring termios (ratatui-image 12 on timeout) cannot leak a broken
/// mode past exit. `None` = raw mode failed, nothing was written to the terminal.
pub fn guarded_query<R>(
    enter_raw: impl FnOnce() -> std::io::Result<()>,
    query: impl FnOnce() -> R,
) -> Option<R> {
    match enter_raw() {
        Ok(()) => Some(query()),
        Err(err) => {
            tracing::debug!(%err, "inline images: raw mode unavailable, probe skipped");
            None
        }
    }
}

/// Startup probe (call before the event loop reads stdin). Never blocks for longer than
/// [`PROBE_TIMEOUT_MS`] after the terminal stops answering; no picker = text fallback.
///
/// When it queries, it leaves the terminal in crossterm raw mode (crossterm saved the pristine
/// termios first, so `disable_raw_mode` at exit restores it byte-for-byte even when the query
/// timed out); the caller must enter / leave the TUI terminal as usual, or call
/// `crossterm::terminal::disable_raw_mode` if it does not.
#[must_use]
pub fn probe_terminal_graphics(enabled: bool) -> GraphicsProbe {
    let gate = probe_gate(
        enabled,
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
        |k| std::env::var(k).ok(),
    );
    if let Err(reason) = gate {
        tracing::debug!(?reason, "inline images: graphics probe skipped");
        return GraphicsProbe::default();
    }
    let options = QueryStdioOptions {
        timeout_ms: PROBE_TIMEOUT_MS,
        ..QueryStdioOptions::default()
    };
    let Some(result) = guarded_query(crossterm::terminal::enable_raw_mode, || {
        Picker::from_query_stdio_with_options(options)
    }) else {
        return GraphicsProbe::default();
    };
    let picker = match result {
        Ok(picker) => {
            let protocol = picker.protocol_type();
            let kept = graphics_picker(picker);
            tracing::debug!(?protocol, enabled = kept.is_some(), "inline images: probe");
            kept
        }
        Err(err) => {
            tracing::debug!(%err, "inline images: probe failed");
            None
        }
    };
    GraphicsProbe {
        picker,
        queried: true,
    }
}

/// How long after the probe a late terminal reply is still filtered out of the key stream.
pub const PROBE_REPLY_WINDOW: Duration = Duration::from_secs(60);
/// Bytes of one reply arrive in a single burst; a longer gap between keys means a human typed.
pub const PROBE_REPLY_GAP: Duration = Duration::from_millis(100);
/// Longest reply payload swallowed before giving up (Kitty replies are a few dozen bytes).
pub const PROBE_REPLY_MAX_KEYS: usize = 256;

/// Drops terminal replies to the startup probe that arrive after its timeout (slow SSH, slow
/// terminal), so they are never dispatched as keystrokes.
///
/// crossterm already discards the device-attributes, cell-size and status-report CSI replies; the
/// Kitty graphics reply is an APC string (`ESC _ G… ESC \`), which crossterm decodes as `alt-_`,
/// printable keys and `alt-\`. The filter buffers a burst that starts with `alt-_` (APC),
/// `alt-]` (OSC) or `alt-P` (DCS), or with a bare Esc followed by a plain `_`, `]` or `P` (a reply
/// split after ESC on a slow link, P-37), and drops it when it ends with ST (`alt-\`) or BEL. A
/// real Esc press is therefore delayed by up to [`PROBE_REPLY_GAP`] inside the window. Anything
/// else (a slow gap, a non-printable key, an over-long burst) replays the buffered keys unchanged,
/// so a real `alt-_` press is only delayed by [`PROBE_REPLY_GAP`], never lost. Active for
/// [`PROBE_REPLY_WINDOW`] after a probe that queried the terminal.
#[derive(Debug, Default)]
pub struct ProbeReplyFilter {
    armed_until: Option<std::time::Instant>,
    pending: Vec<crossterm::event::KeyEvent>,
    last: Option<std::time::Instant>,
}

impl ProbeReplyFilter {
    /// Armed for [`PROBE_REPLY_WINDOW`] from `now` when the probe queried the terminal.
    #[must_use]
    pub fn new(queried: bool, now: std::time::Instant) -> Self {
        Self {
            armed_until: queried.then(|| now + PROBE_REPLY_WINDOW),
            ..Self::default()
        }
    }

    /// Feed one key press; returns the keys to dispatch now (in order).
    pub fn push(
        &mut self,
        key: crossterm::event::KeyEvent,
        now: std::time::Instant,
    ) -> Vec<crossterm::event::KeyEvent> {
        let mut out = self.flush_stale(now);
        let armed = self.armed_until.is_some_and(|until| now <= until);
        if self.pending.is_empty() {
            // A bare Esc may be the first half of a reply split after ESC (P-37).
            if armed && (is_reply_introducer(&key) || is_bare_esc(&key)) {
                self.pending.push(key);
                self.last = Some(now);
            } else {
                out.push(key);
            }
            return out;
        }
        if self.pending.len() == 1 && is_bare_esc(&self.pending[0]) {
            if is_split_introducer(&key) {
                self.pending.push(key);
                self.last = Some(now);
                return out;
            }
            // Not a reply: replay the Esc, then handle this key normally.
            out.append(&mut self.pending);
            self.last = None;
            out.extend(self.push(key, now));
            return out;
        }
        if is_reply_terminator(&key) {
            tracing::debug!(keys = self.pending.len() + 1, "dropped late terminal reply");
            self.pending.clear();
            self.last = None;
            return out;
        }
        if is_reply_payload(&key) && self.pending.len() < PROBE_REPLY_MAX_KEYS {
            self.pending.push(key);
            self.last = Some(now);
            return out;
        }
        out.append(&mut self.pending);
        self.last = None;
        out.extend(self.push(key, now));
        out
    }

    /// Replay a buffered burst that went quiet for longer than [`PROBE_REPLY_GAP`].
    pub fn flush_stale(&mut self, now: std::time::Instant) -> Vec<crossterm::event::KeyEvent> {
        match self.last {
            Some(last) if now.saturating_duration_since(last) > PROBE_REPLY_GAP => {
                self.last = None;
                std::mem::take(&mut self.pending)
            }
            _ => Vec::new(),
        }
    }

    /// True while a possible reply is buffered (poll a little sooner to replay it on time).
    #[must_use]
    pub fn is_pending(&self) -> bool {
        !self.pending.is_empty()
    }
}

fn is_alt_char(key: &crossterm::event::KeyEvent, c: char) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char(c)
}

fn is_reply_introducer(key: &crossterm::event::KeyEvent) -> bool {
    is_alt_char(key, '_') || is_alt_char(key, ']') || is_alt_char(key, 'P')
}

fn is_bare_esc(key: &crossterm::event::KeyEvent) -> bool {
    key.code == crossterm::event::KeyCode::Esc && key.modifiers.is_empty()
}

/// `_` (APC), `]` (OSC) or `P` (DCS) as a plain key: the introducer of a reply whose ESC
/// arrived alone (a slow link split it), so crossterm emitted a bare Esc first.
fn is_split_introducer(key: &crossterm::event::KeyEvent) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    matches!(key.code, KeyCode::Char('_' | ']' | 'P'))
        && (key.modifiers - KeyModifiers::SHIFT).is_empty()
}

fn is_reply_terminator(key: &crossterm::event::KeyEvent) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    is_alt_char(key, '\\')
        || (key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('g'))
}

fn is_reply_payload(key: &crossterm::event::KeyEvent) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    match key.code {
        KeyCode::Char(c) => {
            (c.is_ascii_graphic() || c == ' ') && (key.modifiers - KeyModifiers::SHIFT).is_empty()
        }
        _ => false,
    }
}

/// Decode fetched image bytes with allocation limits, downscaled to [`MAX_DECODED_SIDE`].
pub fn decode_image(bytes: &[u8]) -> Result<DynamicImage, String> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("unreadable image: {e}"))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_SIDE);
    limits.max_image_height = Some(MAX_SOURCE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|e| format!("unsupported image: {e}"))?;
    if img.width() == 0 || img.height() == 0 {
        return Err("empty image".to_owned());
    }
    Ok(
        if img.width() > MAX_DECODED_SIDE || img.height() > MAX_DECODED_SIDE {
            img.thumbnail(MAX_DECODED_SIDE, MAX_DECODED_SIDE)
        } else {
            img
        },
    )
}

/// `(alt, url)` of every `![alt](url)` image line in readability markdown, in order.
#[must_use]
pub fn image_refs(md: &str) -> Vec<(String, String)> {
    md.lines()
        .filter_map(|l| parse_image_line(l.trim()))
        .collect()
}

/// Parse a markdown image line `![alt](url)`.
#[must_use]
pub fn parse_image_line(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("![")?;
    let (alt, tail) = rest.split_once("](")?;
    let url = tail.strip_suffix(')').unwrap_or(tail).trim();
    let url = url.split_whitespace().next().unwrap_or("");
    Some((alt.trim().to_owned(), url.to_owned()))
}

/// One image of the opened article.
#[derive(Clone)]
pub enum InlineImage {
    Loading,
    Failed(String),
    Ready {
        image: Arc<DynamicImage>,
        /// Protocol encoded for the last drawn size (encoding runs once per size).
        encoded: RefCell<Option<(Size, Protocol)>>,
    },
}

impl std::fmt::Debug for InlineImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Loading => f.write_str("Loading"),
            Self::Failed(e) => f.debug_tuple("Failed").field(e).finish(),
            Self::Ready { image, .. } => f
                .debug_struct("Ready")
                .field("width", &image.width())
                .field("height", &image.height())
                .finish_non_exhaustive(),
        }
    }
}

/// Inline-image state of the reader: the terminal's graphics picker (when supported) and the
/// opened article's images.
#[derive(Clone, Default)]
pub struct InlineImages {
    /// `Some` only when the startup probe found Kitty / Sixel / iTerm2 support.
    pub picker: Option<Picker>,
    /// The article whose images are loaded (only one at a time).
    pub item_id: Option<String>,
    /// Image URL → state.
    pub entries: HashMap<String, InlineImage>,
}

impl std::fmt::Debug for InlineImages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InlineImages")
            .field("protocol", &self.picker.as_ref().map(Picker::protocol_type))
            .field("item_id", &self.item_id)
            .field("entries", &self.entries)
            .finish()
    }
}

impl InlineImages {
    /// Images can be drawn in this terminal.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.picker.is_some()
    }

    /// Cell size reserved for `url` of `item_id` in a preview `width` columns wide; `None` keeps
    /// the text-only caption (not supported, not loaded yet, or failed).
    #[must_use]
    pub fn rows_for(&self, item_id: &str, url: &str, width: u16) -> Option<Size> {
        let picker = self.picker.as_ref()?;
        if self.item_id.as_deref() != Some(item_id) {
            return None;
        }
        let Some(InlineImage::Ready { image, .. }) = self.entries.get(url) else {
            return None;
        };
        let available = Size::new(width.min(MAX_IMAGE_COLS), MAX_IMAGE_ROWS);
        let size = Resize::Fit(None).size_for(image, picker.font_size(), available);
        (size.width > 0 && size.height > 0).then_some(size)
    }
}

/// Rows reserved in the rendered preview for one image (line index is in the full line list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageSlot {
    pub line: usize,
    pub url: String,
    pub size: Size,
}

/// Draw the images whose reserved rows are entirely visible in `inner` at `scroll`.
pub fn draw_slots(
    frame: &mut Frame<'_>,
    images: &InlineImages,
    slots: &[ImageSlot],
    inner: Rect,
    scroll: usize,
) {
    let Some(picker) = images.picker.as_ref() else {
        return;
    };
    for slot in slots {
        let Some(top) = slot.line.checked_sub(scroll) else {
            continue;
        };
        if top + usize::from(slot.size.height) > usize::from(inner.height) {
            continue;
        }
        let Some(InlineImage::Ready { image, encoded }) = images.entries.get(&slot.url) else {
            continue;
        };
        let mut cache = encoded.borrow_mut();
        if cache.as_ref().is_none_or(|(s, _)| *s != slot.size) {
            match picker.new_protocol(image.as_ref().clone(), slot.size, Resize::Fit(None)) {
                Ok(p) => *cache = Some((slot.size, p)),
                Err(err) => {
                    tracing::debug!(%err, url = %slot.url, "inline image encode failed");
                    continue;
                }
            }
        }
        let Some((_, protocol)) = cache.as_ref() else {
            continue;
        };
        let rect = Rect::new(
            inner.x,
            inner.y + u16::try_from(top).unwrap_or(u16::MAX),
            slot.size.width.min(inner.width),
            slot.size.height,
        );
        frame.render_widget(Image::new(protocol), rect);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn probe_is_skipped_when_it_could_hang_or_mislead() {
        let kitty = env_of(&[("TERM", "xterm-kitty")]);
        assert_eq!(probe_gate(true, true, true, &kitty), Ok(()));
        assert_eq!(
            probe_gate(false, true, true, &kitty),
            Err(ProbeSkip::Disabled)
        );
        assert_eq!(
            probe_gate(true, false, true, &kitty),
            Err(ProbeSkip::NotATerminal)
        );
        assert_eq!(
            probe_gate(true, true, false, &kitty),
            Err(ProbeSkip::NotATerminal)
        );
        assert_eq!(
            probe_gate(true, true, true, env_of(&[("TERM", "dumb")])),
            Err(ProbeSkip::DumbTerminal)
        );
        for env in [
            env_of(&[
                ("TERM", "tmux-256color"),
                ("TMUX", "/tmp/tmux-1/default,1,0"),
            ]),
            env_of(&[
                ("TERM", "xterm-256color"),
                ("TMUX", "/tmp/tmux-1/default,1,0"),
            ]),
            env_of(&[("TERM", "screen-256color")]),
            env_of(&[("TERM", "xterm"), ("STY", "123.pts-0")]),
            env_of(&[("TERM", "xterm"), ("TERM_PROGRAM", "tmux")]),
        ] {
            assert_eq!(
                probe_gate(true, true, true, env),
                Err(ProbeSkip::Multiplexer)
            );
        }
        // R1T-1: Terminal.app has no graphics protocol; tmux inside it is still a multiplexer.
        assert_eq!(
            probe_gate(
                true,
                true,
                true,
                env_of(&[
                    ("TERM", "xterm-256color"),
                    ("TERM_PROGRAM", "Apple_Terminal")
                ])
            ),
            Err(ProbeSkip::NoGraphics)
        );
        assert_eq!(
            probe_gate(
                true,
                true,
                true,
                env_of(&[
                    ("TERM", "xterm-256color"),
                    ("TERM_PROGRAM", "Apple_Terminal"),
                    ("TMUX", "/tmp/tmux-1/default,1,0"),
                ])
            ),
            Err(ProbeSkip::Multiplexer)
        );
    }

    #[test]
    fn halfblocks_is_not_a_graphics_protocol() {
        let mut p = Picker::halfblocks();
        assert!(graphics_picker(p.clone()).is_none());
        for proto in [
            ProtocolType::Kitty,
            ProtocolType::Sixel,
            ProtocolType::Iterm2,
        ] {
            p.set_protocol_type(proto);
            assert!(graphics_picker(p.clone()).is_some(), "{proto:?}");
        }
    }

    #[test]
    fn image_lines_parse_alt_and_url() {
        let md = "# T\n\ntext ![no](inline)\n![A chart](https://example.com/a.png)\n\n![](http://127.0.0.1:1/b.png \"t\")\n";
        assert_eq!(
            image_refs(md),
            vec![
                ("A chart".to_owned(), "https://example.com/a.png".to_owned()),
                (String::new(), "http://127.0.0.1:1/b.png".to_owned()),
            ]
        );
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, _| image::Rgb([(x % 255) as u8, 80, 160]));
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(img)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn decode_downscales_and_rejects_garbage() {
        let small = decode_image(&png(40, 20)).unwrap();
        assert_eq!((small.width(), small.height()), (40, 20));
        let big = decode_image(&png(2048, 512)).unwrap();
        assert!(big.width() <= MAX_DECODED_SIDE && big.height() <= MAX_DECODED_SIDE);
        assert_eq!(big.width(), MAX_DECODED_SIDE);
        assert!(decode_image(b"<html>not an image</html>").is_err());
        assert!(decode_image(&[]).is_err());
    }

    fn drawn_cells(imgs: &InlineImages, slot: &ImageSlot, height: u16, scroll: usize) -> usize {
        let mut term =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, height)).unwrap();
        term.draw(|f| draw_slots(f, imgs, std::slice::from_ref(slot), f.area(), scroll))
            .unwrap();
        term.backend()
            .buffer()
            .content()
            .iter()
            .filter(|c| c.symbol() == "▀" || c.symbol() == "▄")
            .count()
    }

    #[test]
    fn images_are_drawn_only_when_entirely_visible() {
        let url = "http://127.0.0.1:1/a.png";
        let mut imgs = InlineImages {
            picker: Some(Picker::halfblocks()),
            item_id: Some("item".to_owned()),
            entries: HashMap::new(),
        };
        imgs.entries.insert(
            url.to_owned(),
            InlineImage::Ready {
                image: Arc::new(decode_image(&png(160, 80)).unwrap()),
                encoded: RefCell::new(None),
            },
        );
        let size = imgs.rows_for("item", url, 40).unwrap();
        let slot = ImageSlot {
            line: 2,
            url: url.to_owned(),
            size,
        };
        let full = drawn_cells(&imgs, &slot, 12, 0);
        assert!(full > 0);
        assert_eq!(
            drawn_cells(&imgs, &slot, 12, 2),
            full,
            "scrolled to its top row"
        );
        assert_eq!(drawn_cells(&imgs, &slot, 12, 3), 0, "top row scrolled off");
        assert_eq!(
            drawn_cells(&imgs, &slot, 2 + size.height - 1, 0),
            0,
            "bottom row below the pane"
        );
        // Encoded once per size and reused.
        let InlineImage::Ready { encoded, .. } = &imgs.entries[url] else {
            unreachable!()
        };
        assert_eq!(encoded.borrow().as_ref().map(|(s, _)| *s), Some(size));
        // No picker (text fallback): nothing drawn even with a decoded image.
        imgs.picker = None;
        assert_eq!(drawn_cells(&imgs, &slot, 12, 0), 0);
    }

    #[test]
    fn rows_are_reserved_only_for_the_open_article_once_decoded() {
        let mut imgs = InlineImages::default();
        let url = "http://127.0.0.1:1/a.png";
        imgs.item_id = Some("item".to_owned());
        imgs.entries.insert(
            url.to_owned(),
            InlineImage::Ready {
                image: Arc::new(decode_image(&png(200, 100)).unwrap()),
                encoded: RefCell::new(None),
            },
        );
        assert_eq!(imgs.rows_for("item", url, 60), None, "no picker: text only");
        imgs.picker = Some(Picker::halfblocks());
        let size = imgs.rows_for("item", url, 60).unwrap();
        assert!(size.width <= 60 && size.height <= MAX_IMAGE_ROWS && size.height > 0);
        assert_eq!(imgs.rows_for("other", url, 60), None);
        imgs.entries.insert(url.to_owned(), InlineImage::Loading);
        assert_eq!(imgs.rows_for("item", url, 60), None);
    }

    // ---- R2-1: probe termios guard and late-reply filter ----

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    #[test]
    fn r2_1_query_runs_only_inside_saved_raw_mode() {
        let order = RefCell::new(Vec::new());
        let got = guarded_query(
            || {
                order.borrow_mut().push("raw");
                Ok(())
            },
            || {
                order.borrow_mut().push("query");
                7
            },
        );
        assert_eq!(got, Some(7));
        assert_eq!(*order.borrow(), ["raw", "query"]);

        let ran = RefCell::new(false);
        let got = guarded_query(
            || Err(std::io::Error::other("no tty")),
            || {
                *ran.borrow_mut() = true;
            },
        );
        assert_eq!(got, None);
        assert!(
            !*ran.borrow(),
            "no query may be written without the termios guard"
        );
    }

    /// Keys as crossterm 0.29 decodes raw input: `ESC x` is `alt-x`, uppercase gets SHIFT, CSI
    /// replies (`ESC [ … c`, `… t`, `… n`) are discarded by crossterm itself and never show up.
    fn decode(bytes: &str) -> Vec<KeyEvent> {
        let mut out = Vec::new();
        let mut chars = bytes.chars();
        while let Some(c) = chars.next() {
            let (c, mut mods) = if c == '\x1b' {
                (chars.next().unwrap(), KeyModifiers::ALT)
            } else {
                (c, KeyModifiers::NONE)
            };
            if c == '\x07' {
                out.push(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
                continue;
            }
            if c.is_ascii_uppercase() {
                mods |= KeyModifiers::SHIFT;
            }
            out.push(KeyEvent::new(KeyCode::Char(c), mods));
        }
        out
    }

    fn feed(filter: &mut ProbeReplyFilter, keys: &[KeyEvent], at: Instant) -> Vec<KeyEvent> {
        keys.iter().flat_map(|k| filter.push(*k, at)).collect()
    }

    #[test]
    fn r2_1_late_kitty_reply_is_dropped_not_dispatched_as_keys() {
        let t0 = Instant::now();
        let mut f = ProbeReplyFilter::new(true, t0);
        // The reviewer's 3 s late reply (Kitty OK; DA1/cell-size/DSR never reach the filter).
        let late = decode("\x1b_Gi=31;OK\x1b\\");
        assert!(feed(&mut f, &late, t0 + Duration::from_secs(3)).is_empty());
        assert!(!f.is_pending());
        assert!(f.flush_stale(t0 + Duration::from_secs(4)).is_empty());
        // An error reply and an OSC reply ending in BEL are dropped too.
        let err = decode("\x1b_Gi=31;ENOTSUPPORTED:no\x1b\\\x1b]11;rgb:0000/0000/0000\x07");
        assert!(feed(&mut f, &err, t0 + Duration::from_secs(5)).is_empty());
        // Normal typing afterwards is untouched.
        let typed = decode("jk");
        assert_eq!(feed(&mut f, &typed, t0 + Duration::from_secs(6)), typed);
    }

    #[test]
    fn r2_1_filter_is_inert_without_a_probe_or_after_its_window() {
        let t0 = Instant::now();
        let late = decode("\x1b_Gi=31;OK\x1b\\");
        let mut off = ProbeReplyFilter::new(false, t0);
        assert_eq!(feed(&mut off, &late, t0), late);
        let mut expired = ProbeReplyFilter::new(true, t0);
        let after = t0 + PROBE_REPLY_WINDOW + Duration::from_secs(1);
        assert_eq!(feed(&mut expired, &late, after), late);
    }

    #[test]
    fn r2_1_real_keys_that_look_like_a_reply_start_are_replayed_in_order() {
        let t0 = Instant::now();
        let mut f = ProbeReplyFilter::new(true, t0);
        let alt_us = KeyEvent::new(KeyCode::Char('_'), KeyModifiers::ALT);
        let j = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
        // A human presses alt-_ : buffered, then replayed once the burst goes quiet.
        assert!(f.push(alt_us, t0).is_empty());
        assert!(f.is_pending());
        assert!(f.flush_stale(t0 + Duration::from_millis(50)).is_empty());
        assert_eq!(f.flush_stale(t0 + PROBE_REPLY_GAP * 2), vec![alt_us]);
        // alt-_ then a slow `j`: both come back, in order.
        assert!(f.push(alt_us, t0).is_empty());
        assert_eq!(f.push(j, t0 + PROBE_REPLY_GAP * 3), vec![alt_us, j]);
        // alt-_ then a non-printable key (enter): replayed at once.
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert!(f.push(alt_us, t0).is_empty());
        assert!(f.push(j, t0).is_empty());
        assert_eq!(f.push(enter, t0), vec![alt_us, j, enter]);
        // An unterminated burst longer than any reply is replayed, not swallowed.
        let x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        let mut out = f.push(alt_us, t0);
        for _ in 0..PROBE_REPLY_MAX_KEYS + 1 {
            out.extend(f.push(x, t0));
        }
        out.extend(f.flush_stale(t0 + PROBE_REPLY_GAP * 2));
        assert_eq!(out.len(), PROBE_REPLY_MAX_KEYS + 2);
        assert_eq!(out[0], alt_us);
    }

    /// P-37: a slow link splits the reply after ESC, so crossterm emits a bare `Esc` and then
    /// plain `_`, `G`, … keys. The filter still recognises and drops the reply.
    #[test]
    fn p37_reply_split_after_esc_is_dropped() {
        let t0 = Instant::now();
        let at = t0 + Duration::from_secs(1);
        let mut f = ProbeReplyFilter::new(true, t0);
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        // Second write, after crossterm's ESC disambiguation: plain chars and the ST as alt-\.
        let rest = decode("_Gi=31;OK\x1b\\");
        let mut out = f.push(esc, at);
        out.extend(feed(&mut f, &rest, at + Duration::from_millis(30)));
        assert!(
            out.is_empty(),
            "late split reply dispatched as keys: {out:?}"
        );
        assert!(!f.is_pending());
        // OSC / DCS split the same way.
        for reply in ["]11;rgb:0000/0000/0000\x07", "P1$r0m\x1b\\"] {
            let mut out = f.push(esc, at);
            out.extend(feed(&mut f, &decode(reply), at + Duration::from_millis(30)));
            assert!(out.is_empty(), "{reply:?}: {out:?}");
        }
    }

    /// P-37: a real Esc press is only delayed by the burst gap, never lost or reordered.
    #[test]
    fn p37_real_esc_is_replayed() {
        let t0 = Instant::now();
        let at = t0 + Duration::from_secs(1);
        let mut f = ProbeReplyFilter::new(true, t0);
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let j = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
        let us = KeyEvent::new(KeyCode::Char('_'), KeyModifiers::NONE);
        // Esc alone: replayed once the burst goes quiet.
        assert!(f.push(esc, at).is_empty());
        assert_eq!(f.flush_stale(at + PROBE_REPLY_GAP * 2), vec![esc]);
        // Esc then a non-introducer key: both at once, in order.
        assert!(f.push(esc, at).is_empty());
        assert_eq!(f.push(j, at), vec![esc, j]);
        // Esc then `_` typed slowly: both replayed in order.
        assert!(f.push(esc, at).is_empty());
        assert_eq!(f.push(us, at + PROBE_REPLY_GAP * 2), vec![esc, us]);
        // Esc + `_` + payload with no terminator: replayed after the gap.
        assert!(f.push(esc, at).is_empty());
        assert!(f.push(us, at).is_empty());
        assert!(f.push(j, at).is_empty());
        assert_eq!(f.flush_stale(at + PROBE_REPLY_GAP * 2), vec![esc, us, j]);
        // Unarmed (no probe / window over): Esc passes straight through.
        let mut off = ProbeReplyFilter::new(false, t0);
        assert_eq!(off.push(esc, at), vec![esc]);
    }

    /// P-38: termios regression through a real pty with a silent peer. Runs the probe in a child
    /// process under `script(1)` and compares `stty -g` before and after. `#[ignore]`d: it needs
    /// `script` and takes the probe timeout. CI runs it in its own step (`.github/workflows/ci.yml`,
    /// "Probe termios regression"); locally: `cargo test -p muster-tui --lib -- --ignored p38`.
    #[test]
    #[ignore = "spawns script(1) with a pty; run explicitly"]
    fn p38_probe_restores_termios_on_a_silent_pty() {
        use std::io::Read as _;
        use std::process::{Command, Stdio};
        if std::env::var_os("MUSTER_P38_CHILD").is_some() {
            // Child: inside the pty. Probe (enters raw mode, queries, times out), then leave raw
            // mode as `run_tui` does when it does not enter the TUI terminal.
            let probe = probe_terminal_graphics(true);
            let _ = crossterm::terminal::disable_raw_mode();
            println!("queried={}", probe.queried);
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let inner = format!(
            "stty -g; MUSTER_P38_CHILD=1 '{}' --exact feeds::images::tests::p38_probe_restores_termios_on_a_silent_pty --ignored --nocapture --test-threads=1; stty -g",
            exe.display()
        );
        let mut cmd = Command::new("script");
        if cfg!(target_os = "macos") {
            cmd.args(["-q", "/dev/null", "sh", "-c", &inner]);
        } else {
            cmd.args(["-qec", &inner, "/dev/null"]);
        }
        let mut child = cmd
            .env_remove("TMUX")
            .env_remove("STY")
            .env_remove("TERM_PROGRAM")
            .env("TERM", "xterm-256color")
            // A pipe that never gets data: the pty peer stays silent (no ^D from EOF).
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("script(1) available");
        let _hold_stdin = child.stdin.take();
        let mut out = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .unwrap();
        let _ = child.wait();
        let stty: Vec<String> = out
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("gfmt1") || l.matches(':').count() > 10)
            .map(without_pendin)
            .collect();
        assert!(out.contains("queried=true"), "probe did not query: {out}");
        assert_eq!(stty.len(), 2, "{out}");
        assert_eq!(stty[0], stty[1], "termios changed by the probe");
    }

    /// Clear `PENDIN` from an `stty -g` line. The tty driver sets it on every switch back to
    /// canonical mode and clears it on the next read; it is not part of the saved state.
    fn without_pendin(line: &str) -> String {
        if let Some(rest) = line.strip_prefix("gfmt1:") {
            // macOS / BSD: `lflag=<hex>`, PENDIN = 0x2000_0000.
            let fields: Vec<String> = rest
                .split(':')
                .map(|f| match f.strip_prefix("lflag=") {
                    Some(hex) => {
                        let v = u64::from_str_radix(hex, 16).unwrap_or(0) & !0x2000_0000;
                        format!("lflag={v:x}")
                    }
                    None => f.to_owned(),
                })
                .collect();
            return format!("gfmt1:{}", fields.join(":"));
        }
        // Linux: `iflag:oflag:cflag:lflag:cc...` in hex, PENDIN = 0o40000.
        let mut fields: Vec<String> = line.split(':').map(str::to_owned).collect();
        if let Some(lflag) = fields.get_mut(3) {
            let v = u64::from_str_radix(lflag, 16).unwrap_or(0) & !0o40000;
            *lflag = format!("{v:x}");
        }
        fields.join(":")
    }
}
