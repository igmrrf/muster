//! Lexer + recursive-descent parser for the §6.5 query language. Never panics; every malformed
//! input yields a typed [`QueryError`].

use std::str::FromStr;

use jiff::civil::Date;

use super::{
    CmpOp, DateField, DateMatch, DateValue, EstMatch, Expr, ExtMatch, IsFlag, OffsetUnit,
    Predicate, Query, QueryError, StatusMatch, text_tokens,
};
use crate::status::TaskStatus;
use crate::task::{Energy, Priority};

/// Maximum accepted query length in characters.
pub const MAX_QUERY_LEN: usize = 4096;

/// Maximum nesting depth of parentheses / negations.
pub const MAX_QUERY_DEPTH: usize = 64;

/// Parse a query string into a typed [`Query`].
///
/// An empty or whitespace-only input yields [`Query::all`].
pub fn parse_query(input: &str) -> Result<Query, QueryError> {
    let len = input.chars().count();
    if len > MAX_QUERY_LEN {
        return Err(QueryError::TooLong {
            len,
            max: MAX_QUERY_LEN,
        });
    }
    let tokens = lex(input)?;
    if tokens.is_empty() {
        return Ok(Query::all());
    }
    let mut parser = Parser {
        tokens,
        idx: 0,
        depth: 0,
        end_pos: len + 1,
    };
    let expr = parser.parse_or()?;
    match parser.peek() {
        None => Ok(Query { expr: Some(expr) }),
        Some(Tok::RParen(pos)) => Err(QueryError::UnexpectedCloseParen { pos: *pos }),
        Some(other) => Err(QueryError::UnexpectedToken {
            token: other.describe(),
            pos: other.pos(),
        }),
    }
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct Word {
    /// Unquoted text (quotes removed, escapes resolved).
    raw: String,
    /// Byte index into `raw` where the first quoted section begins.
    quote_start: Option<usize>,
    /// 1-based character column of the word start.
    pos: usize,
}

impl Word {
    fn keyword(&self) -> Option<&'static str> {
        if self.quote_start.is_some() {
            return None;
        }
        if self.raw.eq_ignore_ascii_case("and") {
            Some("and")
        } else if self.raw.eq_ignore_ascii_case("or") {
            Some("or")
        } else if self.raw.eq_ignore_ascii_case("not") {
            Some("not")
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    LParen(usize),
    RParen(usize),
    Not(usize),
    Word(Word),
}

impl Tok {
    fn pos(&self) -> usize {
        match self {
            Self::LParen(p) | Self::RParen(p) | Self::Not(p) => *p,
            Self::Word(w) => w.pos,
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::LParen(_) => "(".to_owned(),
            Self::RParen(_) => ")".to_owned(),
            Self::Not(_) => "-".to_owned(),
            Self::Word(w) => w.raw.clone(),
        }
    }

    fn keyword(&self) -> Option<&'static str> {
        match self {
            Self::Word(w) => w.keyword(),
            _ => None,
        }
    }
}

fn lex(input: &str) -> Result<Vec<Tok>, QueryError> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;

    while i < chars.len() {
        let c = chars[i];
        let pos = i + 1;
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        match c {
            '(' => {
                tokens.push(Tok::LParen(pos));
                i += 1;
            }
            ')' => {
                tokens.push(Tok::RParen(pos));
                i += 1;
            }
            '-' => {
                tokens.push(Tok::Not(pos));
                i += 1;
            }
            _ => {
                let mut raw = String::new();
                let mut quote_start = None;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch.is_whitespace() || ch == '(' || ch == ')' {
                        break;
                    }
                    if ch == '"' {
                        let open_pos = i + 1;
                        if quote_start.is_none() {
                            quote_start = Some(raw.len());
                        }
                        i += 1;
                        let mut closed = false;
                        while i < chars.len() {
                            let qc = chars[i];
                            if qc == '\\' && i + 1 < chars.len() {
                                raw.push(chars[i + 1]);
                                i += 2;
                                continue;
                            }
                            if qc == '"' {
                                closed = true;
                                i += 1;
                                break;
                            }
                            raw.push(qc);
                            i += 1;
                        }
                        if !closed {
                            return Err(QueryError::UnterminatedQuote { pos: open_pos });
                        }
                        continue;
                    }
                    raw.push(ch);
                    i += 1;
                }
                tokens.push(Tok::Word(Word {
                    raw,
                    quote_start,
                    pos,
                }));
            }
        }
    }
    Ok(tokens)
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

struct Parser {
    tokens: Vec<Tok>,
    idx: usize,
    depth: usize,
    end_pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.idx)
    }

    fn next(&mut self) -> Option<Tok> {
        let tok = self.tokens.get(self.idx).cloned();
        if tok.is_some() {
            self.idx += 1;
        }
        tok
    }

    fn enter(&mut self) -> Result<(), QueryError> {
        self.depth += 1;
        if self.depth > MAX_QUERY_DEPTH {
            return Err(QueryError::TooDeep {
                max: MAX_QUERY_DEPTH,
            });
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    /// Ensure an operand follows `after` (a keyword / operator at `pos`).
    fn require_operand(&self, after: &str, pos: usize) -> Result<(), QueryError> {
        match self.peek() {
            None | Some(Tok::RParen(_)) => Err(QueryError::MissingOperand {
                after: after.to_owned(),
                pos,
            }),
            Some(tok) if matches!(tok.keyword(), Some("and" | "or")) => {
                Err(QueryError::MissingOperand {
                    after: after.to_owned(),
                    pos,
                })
            }
            _ => Ok(()),
        }
    }

    fn parse_or(&mut self) -> Result<Expr, QueryError> {
        let mut items = vec![self.parse_and()?];
        while let Some(tok) = self.peek() {
            if tok.keyword() != Some("or") {
                break;
            }
            let pos = tok.pos();
            self.next();
            self.require_operand("or", pos)?;
            items.push(self.parse_and()?);
        }
        Ok(if items.len() == 1 {
            items.remove(0)
        } else {
            Expr::Or(items)
        })
    }

    fn parse_and(&mut self) -> Result<Expr, QueryError> {
        let mut items = vec![self.parse_unary()?];
        loop {
            let Some(tok) = self.peek() else {
                break;
            };
            match tok.keyword() {
                Some("and") => {
                    let pos = tok.pos();
                    self.next();
                    self.require_operand("and", pos)?;
                    items.push(self.parse_unary()?);
                }
                Some("or") => break,
                _ => {
                    if matches!(tok, Tok::RParen(_)) {
                        break;
                    }
                    items.push(self.parse_unary()?);
                }
            }
        }
        Ok(if items.len() == 1 {
            items.remove(0)
        } else {
            Expr::And(items)
        })
    }

    fn parse_unary(&mut self) -> Result<Expr, QueryError> {
        let is_not = match self.peek() {
            Some(Tok::Not(_)) => true,
            Some(tok) => tok.keyword() == Some("not"),
            None => false,
        };
        if is_not {
            let tok = self.next().unwrap_or(Tok::Not(self.end_pos));
            let label = if matches!(tok, Tok::Not(_)) {
                "-"
            } else {
                "not"
            };
            self.require_operand(label, tok.pos())?;
            self.enter()?;
            let inner = self.parse_unary()?;
            self.leave();
            return Ok(Expr::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Expr, QueryError> {
        match self.next() {
            None => Err(QueryError::MissingOperand {
                after: String::new(),
                pos: self.end_pos,
            }),
            Some(Tok::LParen(pos)) => {
                self.enter()?;
                self.require_operand("(", pos)?;
                let expr = self.parse_or()?;
                match self.next() {
                    Some(Tok::RParen(_)) => {
                        self.leave();
                        Ok(expr)
                    }
                    _ => Err(QueryError::UnclosedParen { pos }),
                }
            }
            Some(Tok::RParen(pos)) => Err(QueryError::UnexpectedCloseParen { pos }),
            Some(Tok::Not(pos)) => Err(QueryError::MissingOperand {
                after: "-".to_owned(),
                pos,
            }),
            Some(Tok::Word(word)) => {
                if let Some(kw) = word.keyword() {
                    return Err(QueryError::UnexpectedToken {
                        token: kw.to_owned(),
                        pos: word.pos,
                    });
                }
                parse_term(&word).map(Expr::Pred)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Terms & values
// ---------------------------------------------------------------------------

fn parse_term(word: &Word) -> Result<Predicate, QueryError> {
    let raw = word.raw.as_str();
    let pos = word.pos;

    // Bare quoted phrase: `"webhook retry"`.
    if word.quote_start == Some(0) {
        return text_predicate("text", raw, pos);
    }

    // Sigil shorthands: `@ws`, `+proj`, `#tag`, `^cat`.
    if let Some(sigil) = raw.chars().next()
        && matches!(sigil, '@' | '+' | '#' | '^')
    {
        let value = &raw[1..];
        if value.is_empty() {
            return Err(QueryError::EmptyValue {
                field: sigil.to_string(),
                pos,
            });
        }
        return Ok(match sigil {
            '@' => Predicate::Workspace(value.to_owned()),
            '+' => Predicate::Project(Some(value.to_owned())),
            '#' => Predicate::Tag(Some(value.to_owned())),
            _ => Predicate::Category(Some(value.to_owned())),
        });
    }

    // `field<op>value`; the `:` must appear before any quoted section.
    let unquoted_end = word.quote_start.unwrap_or(raw.len());
    let Some(colon) = raw[..unquoted_end].find(':') else {
        return text_predicate("text", raw, pos);
    };
    let key = raw[..colon].to_ascii_lowercase();
    let after_colon = colon + 1;
    let op_region = &raw[after_colon..unquoted_end];
    let (op, op_len) = if op_region.starts_with(">=") {
        (CmpOp::Ge, 2)
    } else if op_region.starts_with("<=") {
        (CmpOp::Le, 2)
    } else if op_region.starts_with('>') {
        (CmpOp::Gt, 1)
    } else if op_region.starts_with('<') {
        (CmpOp::Lt, 1)
    } else if op_region.starts_with('=') {
        (CmpOp::Eq, 1)
    } else {
        (CmpOp::Eq, 0)
    };
    let value_start = after_colon + op_len;
    let value = &raw[value_start..];
    let quoted = word.quote_start == Some(value_start);
    let ctx = TermCtx {
        key: &key,
        op,
        value,
        quoted,
        pos,
    };
    parse_field(&ctx)
}

struct TermCtx<'a> {
    key: &'a str,
    op: CmpOp,
    value: &'a str,
    quoted: bool,
    pos: usize,
}

impl TermCtx<'_> {
    fn eq_only(&self) -> Result<(), QueryError> {
        if self.op == CmpOp::Eq {
            Ok(())
        } else {
            Err(QueryError::UnsupportedOperator {
                field: self.key.to_owned(),
                op: self.op.as_str().to_owned(),
                pos: self.pos,
            })
        }
    }

    fn non_empty(&self) -> Result<(), QueryError> {
        if self.value.is_empty() && !self.quoted {
            Err(QueryError::EmptyValue {
                field: self.key.to_owned(),
                pos: self.pos,
            })
        } else {
            Ok(())
        }
    }

    fn invalid(&self, expected: &'static str) -> QueryError {
        QueryError::InvalidValue {
            field: self.key.to_owned(),
            value: self.value.to_owned(),
            expected,
            pos: self.pos,
        }
    }

    /// Lower-cased keyword view of the value (`None` when the value was quoted).
    fn keyword(&self) -> Option<String> {
        (!self.quoted).then(|| self.value.to_ascii_lowercase())
    }
}

fn parse_field(ctx: &TermCtx<'_>) -> Result<Predicate, QueryError> {
    if ctx.key.is_empty() {
        return Err(QueryError::UnknownField {
            field: String::new(),
            pos: ctx.pos,
        });
    }
    ctx.non_empty()?;
    match ctx.key {
        "status" | "st" => {
            ctx.eq_only()?;
            let v = ctx.value.to_ascii_lowercase();
            let m = match v.as_str() {
                "open" | "active" => StatusMatch::Open,
                "closed" => StatusMatch::Closed,
                "blocked" => StatusMatch::Blocked,
                other => StatusMatch::Is(TaskStatus::from_str(other).map_err(|_| {
                    ctx.invalid(
                        "open, closed, blocked, inbox, todo, next, in_progress, waiting, someday, done or cancelled",
                    )
                })?),
            };
            Ok(Predicate::Status(m))
        }
        "priority" | "pri" | "prio" => {
            let p = Priority::from_str(ctx.value)
                .map_err(|_| ctx.invalid("none, low, medium, high, urgent or 0-4"))?;
            Ok(Predicate::Priority(ctx.op, p))
        }
        "due" => date_predicate(ctx, DateField::Due),
        "sched" | "scheduled" => date_predicate(ctx, DateField::Scheduled),
        "created" => date_predicate(ctx, DateField::Created),
        "updated" | "modified" => date_predicate(ctx, DateField::Updated),
        "completed" => date_predicate(ctx, DateField::Completed),
        "est" | "estimate" => {
            match ctx.keyword().as_deref() {
                Some("none") => {
                    ctx.eq_only()?;
                    return Ok(Predicate::Estimate(EstMatch::None));
                }
                Some("any") => {
                    ctx.eq_only()?;
                    return Ok(Predicate::Estimate(EstMatch::Any));
                }
                _ => {}
            }
            let mins = parse_duration_minutes(ctx.value)
                .ok_or_else(|| ctx.invalid("a duration like 15m, 1h, 1h30m or 90"))?;
            Ok(Predicate::Estimate(EstMatch::Cmp(ctx.op, mins)))
        }
        "energy" => {
            ctx.eq_only()?;
            let e = match ctx.value.to_ascii_lowercase().as_str() {
                "low" => Energy::Low,
                "medium" | "med" => Energy::Medium,
                "high" => Energy::High,
                _ => return Err(ctx.invalid("low, medium or high")),
            };
            Ok(Predicate::Energy(e))
        }
        "ext" | "external" | "provider" => {
            ctx.eq_only()?;
            let m = match ctx.keyword().as_deref() {
                Some("any") => ExtMatch::Any,
                Some("none") => ExtMatch::None,
                _ => {
                    if ctx.value.is_empty() {
                        return Err(ctx.invalid("a provider name such as github, linear or jira"));
                    }
                    ExtMatch::Provider(ctx.value.to_owned())
                }
            };
            Ok(Predicate::External(m))
        }
        "is" => {
            ctx.eq_only()?;
            let flag = match ctx.value.to_ascii_lowercase().as_str() {
                "assigned" => IsFlag::Assigned,
                "blocked" => IsFlag::Blocked,
                "overdue" => IsFlag::Overdue,
                "external" => IsFlag::External,
                "recurring" => IsFlag::Recurring,
                "subtask" => IsFlag::Subtask,
                "deferred" | "snoozed" => IsFlag::Deferred,
                _ => {
                    return Err(ctx.invalid(
                        "assigned, blocked, overdue, external, recurring, subtask or deferred",
                    ));
                }
            };
            Ok(Predicate::Is(flag))
        }
        "text" | "title" => {
            ctx.eq_only()?;
            text_predicate(ctx.key, ctx.value, ctx.pos)
        }
        "ws" | "workspace" => {
            ctx.eq_only()?;
            let v = strip_sigil(ctx.value, '@', ctx.quoted);
            if v.is_empty() {
                return Err(ctx.invalid("a workspace slug or name"));
            }
            Ok(Predicate::Workspace(v.to_owned()))
        }
        "proj" | "project" => {
            ctx.eq_only()?;
            if ctx.keyword().as_deref() == Some("none") {
                return Ok(Predicate::Project(None));
            }
            let v = strip_sigil(ctx.value, '+', ctx.quoted);
            if v.is_empty() {
                return Err(ctx.invalid("a project slug or name"));
            }
            Ok(Predicate::Project(Some(v.to_owned())))
        }
        "tag" => {
            ctx.eq_only()?;
            if ctx.keyword().as_deref() == Some("none") {
                return Ok(Predicate::Tag(None));
            }
            let v = strip_sigil(ctx.value, '#', ctx.quoted);
            if v.is_empty() {
                return Err(ctx.invalid("a tag name"));
            }
            Ok(Predicate::Tag(Some(v.to_owned())))
        }
        "cat" | "category" => {
            ctx.eq_only()?;
            if ctx.keyword().as_deref() == Some("none") {
                return Ok(Predicate::Category(None));
            }
            let v = strip_sigil(ctx.value, '^', ctx.quoted);
            if v.is_empty() {
                return Err(ctx.invalid("a category name"));
            }
            Ok(Predicate::Category(Some(v.to_owned())))
        }
        other => Err(QueryError::UnknownField {
            field: other.to_owned(),
            pos: ctx.pos,
        }),
    }
}

fn strip_sigil(value: &str, sigil: char, quoted: bool) -> &str {
    if quoted {
        value
    } else {
        value.strip_prefix(sigil).unwrap_or(value)
    }
}

fn text_predicate(field: &str, value: &str, pos: usize) -> Result<Predicate, QueryError> {
    if text_tokens(value).is_empty() {
        return Err(QueryError::InvalidValue {
            field: field.to_owned(),
            value: value.to_owned(),
            expected: "at least one letter or digit",
            pos,
        });
    }
    Ok(Predicate::Text(value.to_owned()))
}

fn date_predicate(ctx: &TermCtx<'_>, field: DateField) -> Result<Predicate, QueryError> {
    match ctx.keyword().as_deref() {
        Some("none") => {
            ctx.eq_only()?;
            return Ok(Predicate::Date(field, DateMatch::None));
        }
        Some("any") => {
            ctx.eq_only()?;
            return Ok(Predicate::Date(field, DateMatch::Any));
        }
        _ => {}
    }
    let value = parse_date_value(ctx.value).ok_or_else(|| {
        ctx.invalid("today, tomorrow, yesterday, sow, eow, som, eom, -3d, +1w, +2m, YYYY-MM-DD, none or any")
    })?;
    Ok(Predicate::Date(field, DateMatch::Cmp(ctx.op, value)))
}

/// Parse a date literal (`today`, `eow`, `-3d`, `+1w`, `2026-12-20`, ...).
fn parse_date_value(raw: &str) -> Option<DateValue> {
    let v = raw.trim().to_ascii_lowercase();
    match v.as_str() {
        "today" | "tod" => return Some(DateValue::Today),
        "tomorrow" | "tom" | "tmr" => return Some(DateValue::Tomorrow),
        "yesterday" | "yest" => return Some(DateValue::Yesterday),
        "sow" => return Some(DateValue::StartOfWeek),
        "eow" => return Some(DateValue::EndOfWeek),
        "som" => return Some(DateValue::StartOfMonth),
        "eom" => return Some(DateValue::EndOfMonth),
        _ => {}
    }
    if let Some(offset) = parse_offset(&v) {
        return Some(offset);
    }
    if v.len() == 10 && v.as_bytes().get(4) == Some(&b'-') {
        return Date::from_str(&v).ok().map(DateValue::Absolute);
    }
    None
}

fn parse_offset(v: &str) -> Option<DateValue> {
    let (sign, rest) = if let Some(r) = v.strip_prefix('-') {
        (-1i64, r)
    } else if let Some(r) = v.strip_prefix('+') {
        (1, r)
    } else {
        (1, v)
    };
    let unit_char = rest.chars().last()?;
    let unit = match unit_char {
        'd' => OffsetUnit::Day,
        'w' => OffsetUnit::Week,
        'm' => OffsetUnit::Month,
        _ => return None,
    };
    let digits = &rest[..rest.len() - 1];
    if digits.is_empty() || digits.len() > 6 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n: i64 = digits.parse().ok()?;
    let amount = i32::try_from(sign * n).ok()?;
    Some(DateValue::Offset { amount, unit })
}

/// Parse `90`, `45m`, `2h`, `1h30m` into minutes (bounded to avoid overflow).
fn parse_duration_minutes(raw: &str) -> Option<u32> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s.len() > 12 {
        return None;
    }
    if s.chars().all(|c| c.is_ascii_digit()) {
        return s.parse::<u32>().ok();
    }
    let mut total: u32 = 0;
    let mut num = String::new();
    let mut saw_unit = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            num.push(ch);
        } else if (ch == 'h' || ch == 'm') && !num.is_empty() {
            let n: u32 = num.parse().ok()?;
            let add = if ch == 'h' { n.checked_mul(60)? } else { n };
            total = total.checked_add(add)?;
            num.clear();
            saw_unit = true;
        } else {
            return None;
        }
    }
    if !num.is_empty() || !saw_unit {
        return None;
    }
    Some(total)
}
