//! What to say when the running daemon has another version than this program.

use std::cmp::Ordering;

/// Where to look when more than one Muster may be installed.
const WHICH: &str = "`which -a muster` lists every copy on your PATH; `muster` runs the first one";

/// The three numbers of a version like `0.1.10`. Anything else, a pre-release too, is `None`.
fn numbers(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.').map(|part| {
        let digits = part.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| part.parse().ok()).flatten()
    });
    let numbers = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(numbers)
}

/// The warning for a daemon of version `daemon` beside a program of version `own`, or `None` when
/// they are the same. `start` is the subcommand that starts the daemon again.
///
/// An update replaces the file only, and the old daemon keeps its jobs until somebody restarts it.
/// A newer daemon must stay: starting this program in its place would bring the old version back.
#[must_use]
pub fn warning(daemon: &str, own: &str, start: &str) -> Option<String> {
    if daemon == own {
        return None;
    }
    let order = numbers(daemon)
        .zip(numbers(own))
        .map(|(daemon, own)| daemon.cmp(&own));
    let advice = match order {
        Some(Ordering::Less) => {
            format!("run `muster daemon stop`, then `muster daemon {start}`")
        }
        Some(Ordering::Greater) => format!("this program is older, update it ({WHICH})"),
        Some(Ordering::Equal) | None => format!("cannot tell which one is newer ({WHICH})"),
    };
    Some(format!(
        "the daemon is v{daemon}, this program v{own}: {advice}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_by_number() {
        let older = "run `muster daemon stop`, then `muster daemon start`";
        let newer = "this program is older, update it (`which -a muster` lists every copy on \
                     your PATH; `muster` runs the first one)";
        for (low, high) in [
            ("0.1.9", "0.1.10"),
            ("0.1.2", "0.1.10"),
            ("0.9.9", "0.10.0"),
            ("0.99.99", "1.0.0"),
            ("9.0.0", "10.0.0"),
        ] {
            assert_eq!(
                warning(low, high, "start").unwrap(),
                format!("the daemon is v{low}, this program v{high}: {older}")
            );
            assert_eq!(
                warning(high, low, "start").unwrap(),
                format!("the daemon is v{high}, this program v{low}: {newer}")
            );
        }
        assert_eq!(warning("0.1.10", "0.1.10", "start"), None);
    }

    #[test]
    fn what_is_not_a_version_gets_a_neutral_text() {
        for other in [
            "?",
            "",
            "next",
            "1",
            "0.2",
            "0.2.",
            "0.2.0.1",
            "0.2.+1",
            "0.2.-1",
            "0.2.0-beta.1",
            "0.1.02",
            "0.2.99999999999999999999",
        ] {
            for (daemon, own) in [(other, "0.1.2"), ("0.1.2", other)] {
                assert_eq!(
                    warning(daemon, own, "install").unwrap(),
                    format!(
                        "the daemon is v{daemon}, this program v{own}: cannot tell which one is \
                         newer (`which -a muster` lists every copy on your PATH; \
                         `muster` runs the first one)"
                    )
                );
            }
        }
    }
}
