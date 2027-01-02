//! `muster summary [--daily|--weekly|--standup] [--ai|--no-ai] [--provider <id>] [--model <id>]
//! [--preview] [--copy] [--json]` (SPEC §10.1, §14).
//!
//! - Default: AI when a provider resolves, otherwise the deterministic template, silently.
//! - `--ai`: AI required; an unconfigured provider is an error (exit `1`).
//! - `--no-ai`: template only; no AI configuration is read and nothing is sent.
//! - `--preview`: print the exact redacted request (keys `[REDACTED]`) and send nothing.
//! - Consent: asked on a terminal (stderr prompt); without a terminal nothing is sent and the
//!   template is printed. The 100 % budget soft stop also falls back to the template.
//! - Refusal, truncation, timeout and network failure fall back to the template (exit `0`,
//!   note on stderr). Successful AI output is cached for Home (`ai_summaries`).
//! - `--copy`: OSC 52 clipboard escape on stderr (works over SSH / tmux), or
//!   `$MUSTER_COPY_COMMAND` when set.

use std::io::{IsTerminal as _, Write as _};
use std::process::{Command, Stdio};

use muster_ai::features::gather::gather;
use muster_ai::features::run::{SummaryEnv, prepare_summary, record};
use muster_ai::features::summary::{Fallback, SummaryData, SummaryKind, ai_label, excluded_footer};
use muster_ai::features::template::{self, TemplateOutput};
use muster_ai::{Overrides, Prepared, ProcessEnv, session};
use muster_core::{Context, MusterConfig};
use muster_store::{AiRepo, Store};
use serde_json::{Value, json};

use crate::error::CliError;
use crate::output::{Clock, Output, shown_line, shown_text};

/// Summary period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    Daily,
    Weekly,
    Standup,
}

impl Period {
    const fn kind(self) -> SummaryKind {
        match self {
            Self::Daily => SummaryKind::Daily,
            Self::Weekly => SummaryKind::Weekly,
            Self::Standup => SummaryKind::Standup,
        }
    }
}

/// AI mode from `--ai` / `--no-ai`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// AI when configured, template otherwise.
    Auto,
    /// `--ai`: AI required.
    Ai,
    /// `--no-ai`: template only.
    NoAi,
}

/// Parsed flags.
#[derive(Debug, Clone)]
pub struct SummaryArgs {
    pub period: Period,
    pub mode: Mode,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub preview: bool,
    pub copy: bool,
    /// `--json` (no streaming to stdout).
    pub json: bool,
}

/// Run `muster summary`.
pub fn run(store: &Store, config: &MusterConfig, args: &SummaryArgs) -> Result<Output, CliError> {
    let clock = Clock::system();
    let kind = args.period.kind();
    let data = gather(
        store.connection(),
        kind,
        clock.now,
        &clock.tz,
        Context::All,
        Vec::new(),
        Vec::new(),
    )?;
    let tmpl = template::render(&data);
    if args.mode == Mode::NoAi {
        if args.preview {
            return Err(
                CliError::user("--preview needs AI: nothing is sent with --no-ai")
                    .with_hint("drop --no-ai to preview the request"),
            );
        }
        return finish(args, template_output(&data, &tmpl, &Fallback::NotRequested));
    }
    let out = ai_or_template(store, config, args, &data, &tmpl)?;
    finish(args, out)
}

fn ai_or_template(
    store: &Store,
    config: &MusterConfig,
    args: &SummaryArgs,
    data: &SummaryData,
    tmpl: &TemplateOutput,
) -> Result<Output, CliError> {
    let conn = store.connection();
    let cfg = &config.config.ai;
    let secrets = muster_sync::default_store();
    let grants = AiRepo::consents(conn)?;
    let usage = session::month_totals(conn, data.now, &data.tz)?;
    let overrides = Overrides {
        provider: args.provider.clone(),
        model: args.model.clone(),
    };
    let env = SummaryEnv {
        cfg,
        env: &ProcessEnv,
        secrets: secrets.as_ref(),
        overrides: &overrides,
        grants: &grants,
        month_usage: &usage,
        trigger: muster_ai::budget::Trigger::OnDemand,
        allow_once: false,
    };
    let prepared = match prepare_summary(&env, data) {
        Ok(p) => p,
        Err(err) => {
            let explicit = args.mode == Mode::Ai || args.preview;
            if explicit && matches!(err, session::PrepareError::Route(_)) {
                return Err(CliError::user(format!("AI summary unavailable: {err}"))
                    .with_hint("use --no-ai for the template summary"));
            }
            if args.preview {
                return Err(CliError::user(format!("nothing to preview: {err}"))
                    .with_hint("use --no-ai for the template summary"));
            }
            let fb = Fallback::from_prepare(&err, &data.context_label());
            return Ok(template_output(data, tmpl, &fb));
        }
    };
    if args.preview {
        let mut out = crate::ai::preview_output(&prepared);
        out.json["sent"] = json!(false);
        out.json["period"] = json!(data.kind.key());
        out.human.push_str("\n\n(preview only: nothing was sent)");
        return Ok(out);
    }
    if let Some(reason) = &prepared.consent {
        if !ask_consent(&prepared, &reason.headline(), args.json) {
            return Ok(template_output(data, tmpl, &Fallback::ConsentDeclined));
        }
        let ids: Vec<_> = prepared.scope.included.iter().map(|e| e.id).collect();
        AiRepo::grant_consent(conn, &prepared.route.spec.id, &ids, data.now)?;
    }
    if prepared.gate == muster_ai::budget::Gate::NeedsAllowOnce {
        eprintln!(
            "Monthly AI budget reached: nothing was sent. Raise ai.monthly_token_budget (Settings > AI) to continue."
        );
        return Ok(template_output(data, tmpl, &Fallback::BudgetStop));
    }
    let stream = !args.json && std::io::stdout().is_terminal();
    let mut on_delta = |d: &str| {
        if stream {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(shown_text(d).as_bytes());
            let _ = out.flush();
        }
    };
    let result = session::run_blocking(&prepared, &mut on_delta, &muster_ai::CancelToken::new());
    if stream {
        println!();
    }
    match result {
        Ok(resp) => {
            let cached = record(conn, cfg, data, &prepared, &resp, data.now)?;
            if let Some(fb) = Fallback::from_finish(resp.finish) {
                eprintln!(
                    "AI reply unusable (finish {}); showing the template",
                    resp.finish.as_str()
                );
                return Ok(template_output(data, tmpl, &fb));
            }
            if resp.text.trim().is_empty() {
                return Ok(template_output(
                    data,
                    tmpl,
                    &Fallback::Failed("empty reply".into()),
                ));
            }
            Ok(ai_output(
                data,
                tmpl,
                &prepared,
                &resp,
                cached.is_some(),
                stream,
            ))
        }
        Err(err) => {
            let why = shown_line(&err.to_string());
            eprintln!("AI request failed ({why}); showing the template");
            Ok(template_output(data, tmpl, &Fallback::from_error(&err)))
        }
    }
}

fn ask_consent(prepared: &Prepared, headline: &str, json: bool) -> bool {
    let interactive = !json && std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    let headline = shown_line(headline);
    let provider = &prepared.route.spec.display_name;
    if !interactive {
        eprintln!(
            "{headline}: not sent. Confirm once in the TUI (or run this command in a terminal) to allow {provider}."
        );
        return false;
    }
    let mut err = std::io::stderr().lock();
    let _ = writeln!(err, "{headline}");
    let _ = writeln!(
        err,
        "This request goes to {provider} ({}). Included: {}.",
        shown_line(&prepared.route.spec.base_url),
        prepared
            .scope
            .included
            .iter()
            .map(|e| shown_line(&e.name))
            .collect::<Vec<_>>()
            .join(", ")
    );
    for (ws, why) in &prepared.scope.excluded {
        let (name, why) = (shown_line(&ws.name), shown_line(&why.label()));
        let _ = writeln!(err, "Excluded (local only): {name} ({why})");
    }
    let _ = write!(err, "Send? [y/N] ");
    let _ = err.flush();
    drop(err);
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim(), "y" | "Y" | "yes")
}

fn base_json(data: &SummaryData, tmpl: &TemplateOutput) -> Value {
    json!({
        "period": data.kind.key(),
        "from": data.period.from.to_string(),
        "to": data.period.to.max(data.period.from).to_string(),
        "heading": tmpl.heading,
        "sections": tmpl.sections.iter().map(|(t, items)| json!({"title": t, "items": items})).collect::<Vec<_>>(),
        "tracked_secs": tmpl.tracked_secs,
    })
}

fn template_output(data: &SummaryData, tmpl: &TemplateOutput, fb: &Fallback) -> Output {
    let mut j = base_json(data, tmpl);
    j["mode"] = json!("template");
    j["label"] = json!(fb.label());
    j["fallback"] = json!(fb.key());
    j["fallback_detail"] = json!(fb.detail());
    j["provider"] = Value::Null;
    j["model"] = Value::Null;
    j["footer"] = json!([]);
    j["cached"] = json!(false);
    j["usage"] = Value::Null;
    j["text"] = json!(tmpl.text);
    let mut human = tmpl.text.clone();
    if *fb != Fallback::NotRequested {
        human.push_str(&format!("\n\n{}", fb.label()));
        if let Some(d) = fb.detail() {
            human.push_str(&format!(" ({d})"));
        }
    }
    Output::new(human, j)
}

fn ai_output(
    data: &SummaryData,
    tmpl: &TemplateOutput,
    prepared: &Prepared,
    resp: &muster_ai::ChatResponse,
    cached: bool,
    streamed: bool,
) -> Output {
    let footer = excluded_footer(&prepared.scope, data);
    let label = ai_label(&prepared.route.spec.display_name, &prepared.route.model);
    let text = resp.text.trim().to_owned();
    let mut copy_text = text.clone();
    if !footer.is_empty() {
        copy_text.push_str("\n\n");
        copy_text.push_str(&footer.join("\n"));
    }
    let mut j = base_json(data, tmpl);
    j["mode"] = json!("ai");
    j["label"] = json!(label);
    j["fallback"] = Value::Null;
    j["fallback_detail"] = Value::Null;
    j["provider"] = json!(prepared.route.spec.id);
    j["model"] = json!(prepared.route.model);
    j["footer"] = json!(footer);
    j["cached"] = json!(cached);
    j["text"] = json!(copy_text);
    j["usage"] = json!({
        "input_tokens": resp.usage.input_tokens,
        "output_tokens": resp.usage.output_tokens,
        "cache_read_tokens": resp.usage.cache_read_tokens,
    });
    let mut human = if streamed { String::new() } else { text };
    if !footer.is_empty() {
        human.push_str("\n\n");
        human.push_str(&footer.join("\n"));
    }
    human.push_str(&format!("\n\n{label}"));
    Output::new(human.trim_start().to_owned(), j)
}

fn finish(args: &SummaryArgs, mut out: Output) -> Result<Output, CliError> {
    if args.copy {
        let text = out.json["text"].as_str().unwrap_or_default().to_owned();
        let via = copy_to_clipboard(&text)?;
        out.json["copied"] = json!(true);
        out.json["copy_via"] = json!(via);
        out.human
            .push_str(&format!("\n(copied to clipboard via {via})"));
    }
    Ok(out)
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(B64[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The OSC 52 clipboard escape for `text` (`ESC ] 52 ; c ; <base64> BEL`).
#[must_use]
pub fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", base64(text.as_bytes()))
}

/// Copy `text`: `$MUSTER_COPY_COMMAND` (split on whitespace) when set, otherwise an OSC 52
/// escape written to stderr (the terminal; works over SSH and tmux). Returns what was used.
pub fn copy_to_clipboard(text: &str) -> Result<String, CliError> {
    let Some(cmdline) = std::env::var("MUSTER_COPY_COMMAND")
        .ok()
        .filter(|v| !v.trim().is_empty())
    else {
        let mut err = std::io::stderr().lock();
        err.write_all(osc52(text).as_bytes())?;
        err.flush()?;
        return Ok("OSC 52".to_owned());
    };
    let mut parts = cmdline.split_whitespace();
    let bin = parts
        .next()
        .ok_or_else(|| CliError::user("empty MUSTER_COPY_COMMAND"))?;
    let mut child = Command::new(bin)
        .args(parts)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| CliError::user(format!("clipboard command `{bin}` failed: {e}")))?;
    if let Some(stdin) = child.stdin.as_mut() {
        stdin.write_all(text.as_bytes())?;
    }
    let status = child.wait()?;
    if !status.success() {
        return Err(CliError::user(format!(
            "clipboard command `{bin}` exited with {status}"
        )));
    }
    Ok(bin.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc52_is_standard_base64() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(osc52("hi"), "\x1b]52;c;aGk=\x07");
    }
}
