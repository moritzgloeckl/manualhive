//! The setup probe: how fast a configured model reads a prompt and
//! writes an answer, and whether that is good enough for "Ask".
//!
//! Every call goes through [`Client`] (address policy, no redirects, key
//! scrubbing, size caps, outbound ledger and `ai_usage` rows under the
//! feature [`super::PROBE_FEATURE`]). The probe sends one tiny warm-up call
//! (so a model server that loads the model on first use does not look
//! slow) and then one small fixed prompt, streamed, timing the first text
//! (prompt speed) and the rest (generation speed). The whole probe is
//! capped at [`MAX_PROBE_TIME`]; clearly too slow generation stops it
//! early; the measured call's retries happen here, outside the timing.
//!
//! The thresholds are below. A model under [`MIN_ANSWER_PARAMS_B`]
//! parameters gets a warning (it invents answers; puts it behind the
//! answerability threshold); a model too slow for interactive answers is
//! recommended for "pages only" (Ask shows the best pages without a
//! generated answer).

use std::time::Duration;

use serde::Serialize;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{AiError, ChatRequest, Client, Message};

/// Models with fewer parameters (billions) invent answers.
pub const MIN_ANSWER_PARAMS_B: f64 = 3.0;
/// Slowest generation (tokens per second) still fine to read along: about
/// reading speed.
pub const MIN_GENERATION_TPS: f64 = 4.0;
/// The prompt of a typical "Ask" (question plus the best pages), tokens.
pub const ASK_PROMPT_TOKENS: f64 = 2000.0;
/// Longest wait for the first word of an answer to such a prompt (s).
pub const MAX_ASK_FIRST_TOKEN_SECS: f64 = 45.0;
/// Slowest prompt reading (tokens per second) that keeps the wait for the
/// first word within [`MAX_ASK_FIRST_TOKEN_SECS`] (about 44; a Raspberry
/// Pi 5 reads about 25).
pub const MIN_PROMPT_TPS: f64 = ASK_PROMPT_TOKENS / MAX_ASK_FIRST_TOKEN_SECS;
/// Most tokens the measured answer may have.
pub const PROBE_MAX_TOKENS: u32 = 128;

/// The fixed instructions of the measured call.
const PROBE_SYSTEM: &str = "You answer questions about household appliance manuals.";
/// The fixed prompt of the measured call (manual-like text, about 200
/// tokens).
pub const PROBE_PROMPT: &str = "Page 42 of a dishwasher manual says:\n\
\"Error codes. E24: the water does not drain. Check that the drain hose is not \
kinked and that the filter is clean. Remove the coarse filter by turning it \
anticlockwise, rinse it under running water and put it back. E25: the drain pump \
is blocked. Switch the appliance off, remove the cover of the pump and take out \
foreign objects. E15: water in the base pan. Switch off the water tap and call \
customer service. Descale the appliance every month when the water is hard; use \
regeneration salt and set the water hardness in the menu. Clean the spray arms \
every three months.\"\n\
In two short sentences, what should someone do when the dishwasher shows E24?";

/// Tokens of a text when the provider does not count them (about four
/// characters each).
fn estimate_tokens(s: &str) -> u64 {
    (s.chars().count() as u64).div_ceil(4).max(1)
}

/// A parameter count such as `3.2B`, `270M` or `7b` in billions.
pub fn parse_size(raw: &str) -> Option<f64> {
    let s = raw.trim().to_ascii_lowercase();
    let (num, scale) = [('b', 1.0), ('m', 0.001), ('t', 1000.0)]
        .into_iter()
        .find_map(|(unit, scale)| s.strip_suffix(unit).map(|n| (n, scale)))?;
    let num = num.trim();
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let n: f64 = num.parse().ok()?;
    (n.is_finite() && n > 0.0).then_some(n * scale)
}

/// The parameter count a model name states (`llama3.2:3b`,
/// `qwen3.5-2b-instruct`, `gemma-4-e4b` (effective 4B),
/// `embeddinggemma:270m`, `mixtral-8x7b`), the largest if several do.
pub fn params_from_name(name: &str) -> Option<f64> {
    name.to_ascii_lowercase()
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '.'))
        .filter_map(|part| {
            let part = part.trim_matches('.');
            // Gemma's "e4b": effective parameters.
            let part = part
                .strip_prefix('e')
                .filter(|r| r.starts_with(|c: char| c.is_ascii_digit()))
                .unwrap_or(part);
            if let Some((n, rest)) = part.split_once('x') {
                let experts: f64 = n.parse().ok()?;
                return parse_size(rest).map(|b| b * experts);
            }
            parse_size(part)
        })
        .reduce(f64::max)
}

/// Why a measurement ended before the answer was complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Cut {
    /// Generation was clearly below [`MIN_GENERATION_TPS`]: no need to
    /// wait for the rest.
    SlowGeneration,
    /// [`MAX_PROBE_TIME`] (or the tuned cap) ran out.
    TimeCap,
}

/// What one measured call showed.
#[derive(Debug, Clone, Serialize)]
pub struct Speed {
    /// Tokens of the fixed prompt (as the provider counted them, or
    /// estimated).
    pub prompt_tokens: u64,
    /// Tokens of the answer (estimated when the measurement was cut).
    pub output_tokens: u64,
    /// From sending the measured request to the first text of the answer
    /// (retry waits not included); when no text came before the cap, the
    /// time waited.
    pub first_token_ms: u64,
    /// The whole measured call.
    pub total_ms: u64,
    /// Prompt reading speed (tokens per second).
    pub prompt_tps: f64,
    /// Generation speed (tokens per second); `None` when the answer came
    /// in one piece and cannot be timed.
    pub generation_tps: Option<f64>,
    /// Why the measurement stopped early, if it did.
    pub cut: Option<Cut>,
}

/// Longest a whole probe may take (warm-up, retries and the measured
/// call). Longer than [`MAX_ASK_FIRST_TOKEN_SECS`], so a model that has not
/// started answering by then is too slow for "Ask" anyway.
pub const MAX_PROBE_TIME: Duration = Duration::from_secs(120);
/// Generation is "clearly" too slow below this share of
/// [`MIN_GENERATION_TPS`] ...
const EARLY_STOP_SHARE: f64 = 0.5;
/// ... measured over at least this long after the first text.
const EARLY_STOP_AFTER: Duration = Duration::from_secs(3);
/// How often a stalled stream is looked at.
const CHECK_EVERY: Duration = Duration::from_millis(250);

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Rounds to one decimal (for display; the thresholds use the same value).
fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// Runs `call` to its end, cancelling `cancel` at `deadline` (the call then
/// ends promptly, with its ledger rows written).
async fn until<F: Future>(call: F, deadline: Instant, cancel: &CancellationToken) -> F::Output {
    tokio::pin!(call);
    tokio::select! {
        r = &mut call => r,
        () = tokio::time::sleep_until(deadline) => {
            cancel.cancel();
            call.await
        }
    }
}

/// The fixed prompt's tokens when the provider does not say.
fn estimated_prompt_tokens() -> u64 {
    estimate_tokens(PROBE_SYSTEM) + estimate_tokens(PROBE_PROMPT)
}

/// Tokens written so far: one a piece, or the text's estimate if larger.
fn written(pieces: u64, text: &str) -> u64 {
    if text.is_empty() {
        0
    } else {
        pieces.max(estimate_tokens(text))
    }
}

/// Measures `client`'s model within `cap`: one warm-up call (so a server
/// that loads the model on first use does not look slow), then the fixed
/// prompt, streamed. The measured call is retried here, not in the client,
/// so a retry's wait never counts as reading time. Clearly too slow
/// generation, or the cap, cuts the measurement short (the call is
/// cancelled, its ledger rows still written).
pub async fn measure(mut client: Client, cap: Duration) -> Result<Speed, AiError> {
    let deadline = Instant::now() + cap;
    let parent = client.scope.cancel.clone();
    // A model that talks more than asked (cut off) is still loaded now.
    client.scope.cancel = parent.child_token();
    let warm = until(
        client.chat(&ChatRequest::user("Reply with the single word OK.", 16)),
        deadline,
        &client.scope.cancel.clone(),
    )
    .await;
    match warm {
        Ok(_) | Err(AiError::Truncated) => {}
        Err(AiError::Cancelled) if !parent.is_cancelled() => return Err(AiError::Timeout),
        Err(e) => return Err(e),
    }
    let tuning = client.ai.tuning();
    client.retries = Some(0);
    let mut attempt = 0u32;
    loop {
        client.scope.cancel = parent.child_token();
        match measure_once(&client, deadline).await {
            Err(e) if e.retryable() && attempt < tuning.retries => {
                let wait = match &e {
                    AiError::Provider {
                        retry_after: Some(a),
                        ..
                    } => *a,
                    _ => tuning.retry_base * 2u32.saturating_pow(attempt),
                }
                .min(tuning.max_retry_wait);
                if Instant::now() + wait >= deadline {
                    return Err(e);
                }
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    () = parent.cancelled() => return Err(AiError::Cancelled),
                }
                attempt += 1;
            }
            r => return r,
        }
    }
}

/// One timed, streamed call of the fixed prompt.
async fn measure_once(client: &Client, deadline: Instant) -> Result<Speed, AiError> {
    let req = ChatRequest {
        system: Some(PROBE_SYSTEM.to_owned()),
        messages: vec![Message::user(PROBE_PROMPT)],
        max_tokens: PROBE_MAX_TOKENS,
    };
    let cancel = client.scope.cancel.clone();
    let (tx, mut rx) = mpsc::channel::<String>(256);
    let started = Instant::now();
    let reader = async move {
        let mut first: Option<Instant> = None;
        let mut last: Option<Instant> = None;
        let mut text = String::new();
        let mut pieces = 0u64;
        let mut cut = None;
        loop {
            let wait = deadline
                .saturating_duration_since(Instant::now())
                .min(CHECK_EVERY);
            match tokio::time::timeout(wait, rx.recv()).await {
                Ok(None) => break,
                Ok(Some(piece)) if !piece.is_empty() => {
                    let now = Instant::now();
                    first.get_or_insert(now);
                    last = Some(now);
                    pieces += 1;
                    text.push_str(&piece);
                }
                Ok(Some(_)) | Err(_) => {}
            }
            let now = Instant::now();
            if now >= deadline {
                cut = Some(Cut::TimeCap);
            } else if let Some(f) = first {
                let secs = now.duration_since(f);
                let rate = written(pieces, &text).saturating_sub(1) as f64 / secs.as_secs_f64();
                if secs >= EARLY_STOP_AFTER && rate < MIN_GENERATION_TPS * EARLY_STOP_SHARE {
                    cut = Some(Cut::SlowGeneration);
                }
            }
            if cut.is_some() {
                cancel.cancel();
                break;
            }
        }
        (first, last, text, pieces, cut)
    };
    let (res, (first, last, text, pieces, cut)) =
        tokio::join!(client.chat_stream(&req, tx), reader);
    let now = Instant::now();
    let total = now.duration_since(started);
    let (prompt_tokens, output_tokens) = match res {
        Ok(r) => (
            if r.usage.input > 0 {
                r.usage.input
            } else {
                estimated_prompt_tokens()
            },
            if r.usage.output > 0 {
                r.usage.output
            } else {
                estimate_tokens(&text)
            },
        ),
        // A cut-off answer is fine for timing: it is exactly max_tokens long.
        Err(AiError::Truncated) => (estimated_prompt_tokens(), u64::from(PROBE_MAX_TOKENS)),
        // Stopped here: what arrived so far.
        Err(AiError::Cancelled) if cut.is_some() => {
            (estimated_prompt_tokens(), written(pieces, &text))
        }
        Err(e) => return Err(e),
    };
    let Some(first) = first else {
        if cut == Some(Cut::TimeCap) {
            // Not a word before the cap: reading is at most this fast.
            return Ok(Speed {
                prompt_tokens,
                output_tokens: 0,
                first_token_ms: ms(total),
                total_ms: ms(total),
                prompt_tps: round1(prompt_tokens as f64 / total.as_secs_f64().max(0.001)),
                generation_tps: None,
                cut,
            });
        }
        return Err(AiError::InvalidOutput(
            "the model answered without any text".into(),
        ));
    };
    // A cut measurement ends now (the next token has not come yet).
    let last = if cut.is_some() {
        now
    } else {
        last.unwrap_or(first)
    };
    let first_token = first.duration_since(started);
    let prompt_tps = prompt_tokens as f64 / first_token.as_secs_f64().max(0.001);
    let gen_secs = last.duration_since(first).as_secs_f64();
    let generation_tps = (output_tokens >= 2 && gen_secs >= 0.005)
        .then(|| (output_tokens - 1) as f64 / gen_secs)
        .map(round1);
    Ok(Speed {
        prompt_tokens,
        output_tokens,
        first_token_ms: ms(first_token),
        total_ms: ms(total),
        prompt_tps: round1(prompt_tps),
        generation_tps,
        cut,
    })
}

/// What the probe warns about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Warning {
    /// Under [`MIN_ANSWER_PARAMS_B`] parameters.
    SmallModel,
    /// Neither the provider nor the name says how big the model is.
    SizeUnknown,
    /// Prompt reading under [`MIN_PROMPT_TPS`].
    SlowPrompt,
    /// Generation under [`MIN_GENERATION_TPS`].
    SlowGeneration,
    /// The speed could not be measured (failed call, or the answer came in
    /// one piece).
    NotMeasured,
}

/// What "Ask" should do with this model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Answers {
    /// Fast enough: pages first, then a generated answer.
    Generate,
    /// Too slow: the best pages only, without a generated answer.
    PagesOnly,
    /// Not measured.
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct Assessment {
    pub warnings: Vec<Warning>,
    pub answers: Answers,
}

/// The warnings and the recommendation for a model of `params_b` billion
/// parameters measured at `speed`.
pub fn assess(params_b: Option<f64>, speed: Option<&Speed>) -> Assessment {
    let mut warnings = Vec::new();
    match params_b {
        Some(b) if b < MIN_ANSWER_PARAMS_B => warnings.push(Warning::SmallModel),
        Some(_) => {}
        None => warnings.push(Warning::SizeUnknown),
    }
    let answers = match speed {
        None => {
            warnings.push(Warning::NotMeasured);
            Answers::Unknown
        }
        Some(s) => {
            // No word before the probe's cap (longer than the longest
            // acceptable wait): reading is too slow, whatever the estimate.
            let no_word = s.cut == Some(Cut::TimeCap) && s.output_tokens == 0;
            let slow_prompt = no_word || s.prompt_tps < MIN_PROMPT_TPS;
            if slow_prompt {
                warnings.push(Warning::SlowPrompt);
            }
            match s.generation_tps {
                Some(g) if g < MIN_GENERATION_TPS => {
                    warnings.push(Warning::SlowGeneration);
                    Answers::PagesOnly
                }
                _ if slow_prompt => Answers::PagesOnly,
                Some(_) => Answers::Generate,
                None => {
                    warnings.push(Warning::NotMeasured);
                    Answers::Unknown
                }
            }
        }
    };
    Assessment { warnings, answers }
}

/// The thresholds, for the UI.
#[derive(Debug, Clone, Serialize)]
pub struct Thresholds {
    pub min_answer_params_b: f64,
    pub min_generation_tps: f64,
    pub min_prompt_tps: f64,
    pub ask_prompt_tokens: f64,
    pub max_ask_first_token_secs: f64,
}

pub fn thresholds() -> Thresholds {
    Thresholds {
        min_answer_params_b: MIN_ANSWER_PARAMS_B,
        min_generation_tps: MIN_GENERATION_TPS,
        min_prompt_tps: round1(MIN_PROMPT_TPS),
        ask_prompt_tokens: ASK_PROMPT_TOKENS,
        max_ask_first_token_secs: MAX_ASK_FIRST_TOKEN_SECS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_from_lists_and_names() {
        assert_eq!(parse_size("3.2B"), Some(3.2));
        assert_eq!(parse_size("270M"), Some(0.27));
        assert_eq!(parse_size("q4"), None);
        assert_eq!(parse_size("b"), None);
        for (name, b) in [
            ("llama3.2:3b", Some(3.0)),
            ("qwen3.5-2b-instruct-q4_k_m", Some(2.0)),
            ("gemma-4-e4b", Some(4.0)),
            ("gemma4:e2b", Some(2.0)),
            ("embeddinggemma:270m", Some(0.27)),
            ("mixtral-8x7b", Some(56.0)),
            ("qwen3-30b-a3b", Some(30.0)),
            ("Qwen3-VL-4B-Instruct", Some(4.0)),
            ("mistral-7b-v0.3", Some(7.0)),
            ("phi4-mini", None),
            ("claude-opus-5-5", None),
            ("gpt-oss", None),
        ] {
            assert_eq!(params_from_name(name), b, "{name}");
        }
    }

    fn speed(prompt_tps: f64, generation_tps: Option<f64>) -> Speed {
        Speed {
            prompt_tokens: 200,
            output_tokens: 40,
            first_token_ms: 100,
            total_ms: 1000,
            prompt_tps,
            generation_tps,
            cut: None,
        }
    }

    #[test]
    fn the_thresholds_decide() {
        let a = assess(Some(4.0), Some(&speed(300.0, Some(9.0))));
        assert_eq!(
            (a.answers, a.warnings.as_slice()),
            (Answers::Generate, &[][..])
        );
        let a = assess(Some(2.0), Some(&speed(300.0, Some(9.0))));
        assert_eq!(a.answers, Answers::Generate);
        assert_eq!(a.warnings, vec![Warning::SmallModel]);
        let a = assess(Some(4.0), Some(&speed(25.0, Some(9.0))));
        assert_eq!(a.answers, Answers::PagesOnly);
        assert_eq!(a.warnings, vec![Warning::SlowPrompt]);
        let a = assess(Some(4.0), Some(&speed(300.0, Some(2.0))));
        assert_eq!(a.answers, Answers::PagesOnly);
        assert_eq!(a.warnings, vec![Warning::SlowGeneration]);
        let a = assess(None, None);
        assert_eq!(a.answers, Answers::Unknown);
        assert_eq!(a.warnings, vec![Warning::SizeUnknown, Warning::NotMeasured]);
        let a = assess(Some(8.0), Some(&speed(300.0, None)));
        assert_eq!(a.answers, Answers::Unknown);
        // Exactly at the thresholds is enough.
        let a = assess(
            Some(MIN_ANSWER_PARAMS_B),
            Some(&speed(
                round1(MIN_PROMPT_TPS) + 0.1,
                Some(MIN_GENERATION_TPS),
            )),
        );
        assert_eq!((a.answers, a.warnings.len()), (Answers::Generate, 0));
        assert!((MIN_PROMPT_TPS - 44.44).abs() < 0.01);
    }
}
