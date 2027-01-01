//! The translation stage with the model left to the caller: [`Engine::translate`](crate::Engine::translate).

pub mod llm_only;
pub mod paragraphs;

use crate::pipeline::{Cancelled, Engine, Hooks, Progress, Stage};
use anyhow::{Result, anyhow};
use babeldoc_ir::{StylesAndFormulasIrDocument, TranslationIrDocument};
use babeldoc_pipeline_stages::runtime::shared_context::SharedContextRoot;
use babeldoc_pipeline_stages::translation::llm_only::DocumentTracking;
use babeldoc_pipeline_stages::translation::ordinary::{PlaceholderPatterns, PlaceholderRegex, RegexMatch};
use babeldoc_pipeline_stages::translation::python_semantics::python_strip;
use llm_only::{PromptSettings, Retry, ScheduledWork, Work};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

/// The tokens that stand for formulas and styles in the text a model gets.
pub trait Placeholders {
    /// Token and regular expression for `id`, which may itself be `\d+`. `method` is the name BabelDOC's Python translators give it:
    /// `get_formular_placeholder`, `get_rich_text_left_placeholder` or `get_rich_text_right_placeholder`.
    fn placeholder(&self, method: &str, id: &str) -> Result<(String, String)>;
}

/// Regular expressions as Python's `re` reads them.
pub trait Regex: PlaceholderRegex<Error = anyhow::Error> {}
impl<T: PlaceholderRegex<Error = anyhow::Error>> Regex for T {}

/// The placeholders of BabelDOC's OpenAI translator: `{v1}` and `<style id='1'>…</style>`.
struct ModelPlaceholders;

impl Placeholders for ModelPlaceholders {
    fn placeholder(&self, method: &str, id: &str) -> Result<(String, String)> {
        Ok(match method {
            "get_formular_placeholder" => (format!("{{v{id}}}"), format!(r"\{{\s*v\s*{id}\s*\}}")),
            "get_rich_text_left_placeholder" => (format!("<style id='{id}'>"), format!(r"<\s*style\s*id\s*=\s*'\s*{id}\s*'\s*>")),
            "get_rich_text_right_placeholder" => ("</style>".to_owned(), r"<\s*/\s*style\s*>".to_owned()),
            other => return Err(anyhow!("there is no placeholder {other}")),
        })
    }
}

/// Compiled patterns, each once. Positions are counted in characters, as in Python.
#[derive(Default)]
struct Patterns {
    known: HashMap<(String, bool), u64>,
    compiled: Vec<regex::Regex>,
}

impl PlaceholderRegex for Patterns {
    type Error = anyhow::Error;

    fn compile(&mut self, pattern: &str, ignore_case: bool) -> Result<u64> {
        let key = (pattern.to_owned(), ignore_case);
        if let Some(id) = self.known.get(&key) {
            return Ok(*id);
        }
        self.compiled.push(regex::RegexBuilder::new(pattern).case_insensitive(ignore_case).build()?);
        let id = self.compiled.len() as u64 - 1;
        self.known.insert(key, id);
        Ok(id)
    }

    /// Python's `re.match`: at the start of the text only.
    fn matches(&mut self, pattern: u64, text: &str) -> Result<bool> {
        Ok(self.compiled[pattern as usize].find(text).is_some_and(|found| found.start() == 0))
    }

    fn find_all(&mut self, pattern: u64, text: &str) -> Result<Vec<RegexMatch>> {
        let at = |byte: usize| text[..byte].chars().count();
        let read = |found: regex::Captures<'_>| {
            let whole = found.get_match();
            RegexMatch {
                full: whole.as_str().to_owned(),
                start: at(whole.start()),
                end: at(whole.end()),
                groups: (1..found.len()).map(|i| found.get(i).map(|g| (at(g.start()), at(g.end())))).collect(),
            }
        };
        Ok(self.compiled[pattern as usize].captures_iter(text).map(read).collect())
    }
}

/// One paragraph as the model sees it.
#[derive(Clone, Copy, Debug)]
pub struct SourceText<'a> {
    /// Place of the page in the document and of the paragraph on the page.
    pub page: usize,
    pub paragraph: usize,
    /// BabelDOC's name for the paragraph, new in every run.
    pub debug_id: Option<&'a str>,
    /// What the layout model calls the area, such as `title` or `plain text`.
    pub layout_label: Option<&'a str>,
    /// With placeholders for formulas and styles.
    pub text: &'a str,
}

/// One call of the model.
pub struct Request<'a> {
    /// The prompt BabelDOC writes, with its rules, the title, the matching glossary entries and the paragraphs.
    pub prompt: &'a str,
    /// What the prompt asks to translate. Some batches hold the two halves of a paragraph that a page or column cuts.
    pub paragraphs: Vec<SourceText<'a>>,
    /// The paragraphs of a batch: BabelDOC wants a JSON list of `id` and `output`. Otherwise it is one paragraph whose answer in a batch was
    /// missing or broken, and it wants the plain translation.
    pub is_batch: bool,
    /// Tokens of the paragraphs alone.
    pub token_count: usize,
}

pub enum Answer {
    /// What a model wrote after reading the prompt.
    Text(String),
    /// One translation for each of the paragraphs, for a caller that did not use the prompt.
    Paragraphs(Vec<String>),
}

pub enum AskError {
    /// No answer to this request. The paragraphs of a batch are asked for again one by one; a paragraph asked for alone stays as it is.
    Failed(String),
    /// No more requests: the run ends with this error.
    Stop(anyhow::Error),
}

/// Asks the model. Called from as many threads at once as [`Settings::workers`](crate::Settings::workers) says.
pub type Ask<'a> = dyn Fn(&Request<'_>) -> Result<Answer, AskError> + Sync + 'a;

pub struct Translated {
    pub document: TranslationIrDocument,
    /// Every paragraph with its prompt, placeholders and answer: `to_json` gives BabelDOC's `translate_tracking.json`.
    pub tracking: DocumentTracking,
    /// Good answers, answers asked for again, and all answers.
    pub counts: (usize, usize, usize),
}

fn requested(work: &Work, min_length: usize) -> Vec<SourceText<'_>> {
    let is_long = |job: &&paragraphs::Job| job.input.as_ref().is_some_and(|input| input.text.chars().count() >= min_length);
    work.jobs.iter().filter(is_long).zip(&work.inputs).map(|(job, text)| source_text(job, text)).collect()
}

fn source_text<'a>(job: &'a paragraphs::Job, text: &'a str) -> SourceText<'a> {
    SourceText {
        page: job.page,
        paragraph: job.paragraph,
        debug_id: job.debug_id.as_deref(),
        layout_label: job.layout_label.as_deref(),
        text,
    }
}

/// Runs `ask` for every item on `workers` threads and hands each answer to `take` on this one. Ends early on the first error of `take` or a
/// [`AskError::Stop`].
fn ask_all<T: Sync>(
    items: &[T],
    workers: usize,
    ask: impl Fn(&T) -> Result<String, AskError> + Sync,
    mut take: impl FnMut(usize, Result<String, String>) -> Result<()>,
) -> Result<()> {
    let (next, stopped) = (AtomicUsize::new(0), AtomicBool::new(false));
    let (send, receive) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..workers.clamp(1, items.len().max(1)) {
            let (send, next, stopped, ask) = (send.clone(), &next, &stopped, &ask);
            scope.spawn(move || {
                while !stopped.load(Ordering::Acquire) {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(at) else { break };
                    if send.send((at, ask(item))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(send);
        let result = receive.iter().try_for_each(|(at, answer)| match answer {
            Ok(text) => take(at, Ok(text)),
            Err(AskError::Failed(message)) => take(at, Err(message)),
            Err(AskError::Stop(error)) => Err(error),
        });
        stopped.store(true, Ordering::Release);
        result
    })
}

/// The text of an answer as BabelDOC reads it from a model.
fn answer_text(answer: Answer, request: &Request<'_>) -> Result<String, AskError> {
    match answer {
        Answer::Text(text) => Ok(text),
        Answer::Paragraphs(texts) if texts.len() != request.paragraphs.len() => Err(AskError::Stop(anyhow!(
            "{} translations for {} paragraphs",
            texts.len(),
            request.paragraphs.len()
        ))),
        Answer::Paragraphs(mut texts) if !request.is_batch => Ok(texts.remove(0)),
        Answer::Paragraphs(texts) => {
            let items = texts.into_iter().enumerate().map(|(id, output)| serde_json::json!({"id": id, "output": output}));
            Ok(serde_json::Value::from_iter(items).to_string())
        }
    }
}

impl Engine {
    /// Translates all paragraphs: first the batches BabelDOC makes of them, then, alone, those whose answer was missing or broken.
    pub fn translate(&self, document: StylesAndFormulasIrDocument, ask: &Ask<'_>, hooks: &dyn Hooks) -> Result<Translated> {
        let min_length = self.settings.min_text_length;
        let prompts = PromptSettings {
            roles: llm_only::role_block(self.settings.custom_prompt.as_deref(), &self.settings.lang_out),
            lang_out: self.settings.lang_out.clone(),
            glossaries: self.settings.glossaries.clone(),
            formula_hints: self.settings.formula_hints,
            min_text_length: min_length,
        };
        let (service, mut regex) = (ModelPlaceholders, Patterns::default());
        let pattern = |method| service.placeholder(method, r"\d+").map(|(_, pattern)| pattern);
        let patterns = PlaceholderPatterns {
            formula: pattern("get_formular_placeholder")?,
            rich_left: pattern("get_rich_text_left_placeholder")?,
            rich_right: pattern("get_rich_text_right_placeholder")?,
        };
        let plan = llm_only::plan_requests(
            &document,
            &SharedContextRoot::new(Vec::new()),
            &service,
            &mut regex,
            &patterns,
            self.settings.rich_text,
            &prompts,
            &self.fonts.mapper,
        )?;
        let progress = Progress::start(hooks, Stage::Translate, plan.stage_total)?;
        progress.add(plan.pre_skipped as u64);
        let mut tracking = plan.tracking;

        let mut works = Vec::new();
        for scheduled in plan.schedule {
            match scheduled {
                ScheduledWork::Batch(work) if !work.inputs.is_empty() => works.push(work),
                ScheduledWork::Batch(work) => progress.add(work.skipped_count as u64),
                ScheduledWork::Checkpoint => {}
            }
        }
        let stop_when_cancelled = || if hooks.is_cancelled() { Err(AskError::Stop(Cancelled.into())) } else { Ok(()) };
        let mut readings: Vec<_> = works.iter().map(|_| None).collect();
        let ask_batch = |work: &Work| {
            stop_when_cancelled()?;
            if let Some(error) = &work.prepare_error {
                return Err(AskError::Failed(error.clone()));
            }
            let paragraphs = requested(work, min_length);
            let request = Request { prompt: &work.prompt, paragraphs, is_batch: true, token_count: work.batch.token_count };
            answer_text(ask(&request)?, &request)
        };
        ask_all(&works, self.settings.workers, ask_batch, |at, answer| {
            let answer = match answer {
                Ok(raw) => Ok((python_strip(&raw).to_owned(), Some(raw))),
                Err(message) => Err((message, None)),
            };
            let reading = llm_only::read_response(&works[at], Some(answer), &prompts, &mut tracking);
            progress.add(reading.reported);
            readings[at] = Some(reading);
            Ok(())
        })?;

        let (mut outputs, mut retries, mut counts) = (Vec::new(), Vec::new(), (0, 0, 0));
        for reading in readings.into_iter().flatten() {
            outputs.extend(reading.outputs);
            retries.extend(reading.retries);
            counts = (counts.0 + reading.counts.0, counts.1 + reading.counts.1, counts.2 + reading.counts.2);
        }
        let ask_again = |retry: &Retry| {
            stop_when_cancelled()?;
            let paragraphs = vec![source_text(&retry.job, &retry.input.text)];
            let request = Request { prompt: &retry.prompt, paragraphs, is_batch: false, token_count: retry.token_count };
            answer_text(ask(&request)?, &request)
        };
        let mut errors = HashMap::new();
        let mut again = HashMap::new();
        ask_all(&retries, self.settings.workers, ask_again, |at, answer| {
            progress.add(1);
            match answer {
                Ok(text) => {
                    again.insert(at, text);
                }
                Err(message) => {
                    let job = &retries[at].job;
                    log::warn!("paragraph {} of page {} stays as it is: {message}", job.paragraph, job.page);
                    errors.insert((job.page, job.paragraph), message);
                }
            }
            Ok(())
        })?;
        outputs.extend(retries.into_iter().enumerate().filter_map(|(at, retry)| Some(retry.answered(again.remove(&at)?))));

        let known = [&patterns.formula, &patterns.rich_left, &patterns.rich_right]
            .into_iter()
            .map(|pattern| regex.compile(pattern, true))
            .collect::<Result<Vec<_>>>()?;
        let document =
            llm_only::finish(document, &plan.by_id, outputs, &errors, &mut tracking, &mut regex, &known, min_length)?;
        progress.end();
        Ok(Translated { document, tracking, counts })
    }
}
