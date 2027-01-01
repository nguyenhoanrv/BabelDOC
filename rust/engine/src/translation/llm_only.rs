//! Batches of paragraphs for a model that answers in JSON, shared with `py_bridge`.
#![allow(clippy::too_many_arguments, clippy::type_complexity, clippy::large_enum_variant)]

use super::paragraphs as ordinary;
use super::{Placeholders, Regex};
use anyhow::Result;
use babeldoc_ir::{
    IneligibleReason, ParagraphTranslationOutcome, PassthroughReason, SkipTranslationReason,
    StylesAndFormulasIrDocument, StylesAndFormulasParagraph, TranslationFailureKind, TranslationIrDocument,
    TranslationParagraph, TranslationParagraphContent, TranslationPath,
};
use babeldoc_pipeline_stages::font_mapper::FontMapper;
use babeldoc_pipeline_stages::runtime::shared_context::SharedContextRoot;
use babeldoc_pipeline_stages::translation::{
    llm_only as stage,
    glossary::Glossary,
    ordinary::{
        self as ordinary_stage, build_passthrough_outcome, build_skipped_translation_outcome,
        build_translated_outcome, classify_passthrough_reason,
    },
    token_count::count_tokens,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, atomic::AtomicBool};

pub enum AppliedLlmParagraph {
    Translated {
        content: Vec<TranslationParagraphContent>,
        normalized_text: String,
        outcome: ParagraphTranslationOutcome,
    },
    Passthrough(PassthroughReason),
}

pub fn apply_llm_output(
    src_para: &StylesAndFormulasParagraph,
    input: &ordinary_stage::TranslateInput,
    output_text: &str,
    fallback: bool,
    fallback_prompt: Option<String>,
    regex: &mut impl Regex,
    hallucination_ids: &[u64],
    slot: &mut ordinary_stage::ParagraphTracking,
) -> Result<AppliedLlmParagraph> {
    let built = ordinary::parse_and_build_llm_output(
        src_para.content(),
        *src_para.style(),
        input,
        output_text,
        regex,
        hallucination_ids,
    )?;
    let translation_unchanged =
        ordinary::response_matches_input(&built.normalized_text, &input.text);
    let placeholder_full_match = built.full_match || translation_unchanged;
    slot.output = Some(built.normalized_text.clone());
    slot.removed_hallucinated_placeholders = built.removed;
    if fallback {
        slot.llm_translate_trackers
            .push(ordinary_stage::LlmTracking {
                input: fallback_prompt.unwrap_or_default(),
                output: output_text.to_owned(),
                placeholder_full_match,
                ..Default::default()
            });
    } else if let Some(last) = slot.llm_translate_trackers.last_mut() {
        last.placeholder_full_match = placeholder_full_match;
    }
    if let Some(reason) = classify_passthrough_reason(
        &built.content,
        translation_unchanged,
        TranslationPath::LlmOnly,
    ) {
        Ok(AppliedLlmParagraph::Passthrough(reason))
    } else {
        let outcome =
            build_translated_outcome(src_para.content(), &built.content, TranslationPath::LlmOnly);
        Ok(AppliedLlmParagraph::Translated {
            content: built.content,
            normalized_text: built.normalized_text,
            outcome,
        })
    }
}

pub fn materialize_applied_paragraph(
    mut src_para: StylesAndFormulasParagraph,
    applied: AppliedLlmParagraph,
) -> TranslationParagraph {
    match applied {
        AppliedLlmParagraph::Translated {
            content,
            normalized_text,
            outcome,
        } => {
            let source_content =
                ordinary::sf_content_to_tr_content(std::mem::take(src_para.content_mut()));
            let mut tr_para = src_para.into_translation(content, source_content, outcome);
            tr_para.set_unicode(Some(normalized_text));
            tr_para
        }
        AppliedLlmParagraph::Passthrough(reason) => {
            let outcome = build_passthrough_outcome(src_para.content(), reason);
            let content =
                ordinary::sf_content_to_tr_content(std::mem::take(src_para.content_mut()));
            src_para.into_translation(content, Vec::new(), outcome)
        }
    }
}

pub fn pages_and_jobs(
    document: &StylesAndFormulasIrDocument,
    root: &SharedContextRoot,
    translator: &dyn Placeholders,
    regex: &mut impl Regex,
    patterns: &ordinary_stage::PlaceholderPatterns,
    allow_rich: bool,
    min_text_length: usize,
    mapper: &FontMapper,
) -> Result<(
    Vec<Vec<stage::ParagraphFacts>>,
    Vec<ordinary::Job>,
    Vec<usize>,
)> {
    let (jobs, page_lengths, _) = ordinary::collect(
        document,
        root,
        translator,
        regex,
        patterns,
        allow_rich,
        min_text_length,
        true,
        mapper,
    )?;
    let mut pages = page_lengths
        .iter()
        .map(|length| vec![None; *length])
        .collect::<Vec<Vec<Option<stage::ParagraphFacts>>>>();
    for job in &jobs {
        pages[job.page][job.paragraph] = Some(stage::ParagraphFacts {
            debug_id: job.debug_id.clone(),
            unicode: job.unicode_present.then(|| job.text.clone()),
            layout_label: job.layout_label.clone(),
            cid: job.cid,
            pure_numeric: job.pure_numeric,
            placeholder_only: job.placeholder_only,
            invisible_metadata: job.invisible_metadata,
            box_y2: job.box_y2,
            title: job.title_paragraph,
        });
    }
    let facts = pages
        .into_iter()
        .map(|page| {
            page.into_iter()
                .map(|value| value.unwrap_or_default())
                .collect()
        })
        .collect();
    Ok((facts, jobs, page_lengths))
}

pub fn role_block(custom_prompt: Option<&str>, lang_out: &str) -> String {
    if let Some(prompt) = custom_prompt.filter(|value| !value.trim().is_empty()) {
        let mut value = prompt.trim().to_owned();
        if !value.contains("Follow all rules strictly.") {
            if !value.ends_with('\n') {
                value.push('\n');
            }
            value.push_str("Follow all rules strictly.");
        }
        value
    } else {
        format!(
            "You are a professional {lang_out} native translator who needs to fluently translate text into {lang_out}.\n\nFollow all rules strictly."
        )
    }
}

#[derive(Clone)]
pub struct Work {
    pub batch: stage::BatchPlan,
    pub jobs: Vec<ordinary::Job>,
    pub prompt: String,
    pub title_context: Option<(String, String)>,
    pub local_title_context: Option<(String, String)>,
    pub inputs: Vec<String>,
    pub prepare_error: Option<String>,
    pub admitted: Arc<AtomicBool>,
    pub tracker_group: usize,
    pub skipped_count: usize,
}

#[derive(Clone)]
pub struct Output {
    pub job: ordinary::Job,
    pub input: ordinary_stage::TranslateInput,
    pub text: String,
    pub fallback: bool,
    pub fallback_prompt: Option<String>,
    pub tracker_kind: stage::GroupKind,
    pub tracker_group: usize,
    pub tracker_index: usize,
}

pub struct FallbackRequest {
    pub input: ordinary_stage::TranslateInput,
    pub text: String,
    pub formula_hint: Option<String>,
    pub paragraph_token_count: usize,
}

pub fn fallback_request(
    job: &ordinary::Job,
    include_formula_hint: bool,
    batch_failed: bool,
) -> Option<FallbackRequest> {
    let input = job.fallback_input.clone()?;
    let paragraph_token_text = if batch_failed {
        &job.tracker_unicode
    } else {
        &job.text
    };
    Some(FallbackRequest {
        text: input.text.clone(),
        formula_hint: include_formula_hint
            .then(|| ordinary::formula_hint(&input))
            .flatten(),
        // A batch-level exception restores paragraph.unicode before counting;
        // an item-level response fallback counts it before the restore.
        paragraph_token_count: count_tokens(paragraph_token_text),
        input,
    })
}


pub enum ScheduledWork {
    Checkpoint,
    Batch(Work),
}

/// What the prompts of a document have in common.
pub struct PromptSettings {
    /// The first block of every prompt, see [`role_block`].
    pub roles: String,
    pub lang_out: String,
    pub glossaries: Vec<Glossary>,
    pub formula_hints: bool,
    pub min_text_length: usize,
}

/// Every request of a document before any is sent.
pub struct RequestPlan {
    pub by_id: HashMap<(usize, usize), ordinary::Job>,
    /// In the order BabelDOC sends them, with the places where it looks for a cancellation.
    pub schedule: Vec<ScheduledWork>,
    pub tracking: stage::DocumentTracking,
    /// Paragraphs the stage counts.
    pub stage_total: usize,
    /// Those of them that are in no request.
    pub pre_skipped: usize,
}

/// Takes the text of every paragraph apart, groups the paragraphs as BabelDOC does and writes the prompts.
pub fn plan_requests(
    document: &StylesAndFormulasIrDocument,
    root: &SharedContextRoot,
    service: &dyn Placeholders,
    regex: &mut impl Regex,
    patterns: &ordinary_stage::PlaceholderPatterns,
    allow_rich: bool,
    settings: &PromptSettings,
    mapper: &FontMapper,
) -> Result<RequestPlan> {
    let initial_first = root.first_paragraph().map(|title| {
        (
            title.debug_id.unwrap_or_default(),
            ordinary::title_hint_text(title.unicode),
        )
    });
    let initial_recent = root.recent_title_paragraph().map(|title| {
        (
            title.debug_id.unwrap_or_default(),
            ordinary::title_hint_text(title.unicode),
        )
    });
    let (facts, mut jobs, page_lengths) = pages_and_jobs(
        document,
        root,
        service,
        regex,
        patterns,
        allow_rich,
        settings.min_text_length,
        mapper,
    )?;
    let first_title = jobs.iter().find(|job| job.title_paragraph).map(|job| {
        (
            job.debug_id.clone().unwrap_or_default(),
            ordinary::title_hint_text(job.unicode_present.then(|| job.text.clone())),
        )
    });
    let cross_title = initial_first.or_else(|| first_title.clone());
    let cross_recent = initial_recent.or(first_title);
    let plans = stage::plan_batches(&facts, settings.min_text_length);
    let cross_page_pairs = plans
        .iter()
        .filter(|plan| plan.kind == stage::GroupKind::CrossPage)
        .filter_map(|plan| match plan.paragraphs.as_slice() {
            [left, right] => Some([(left.page, left.index), (right.page, right.index)]),
            _ => None,
        })
        .collect::<Vec<_>>();
    ordinary::rebuild_cross_page_inputs(
        document,
        &mut jobs,
        &cross_page_pairs,
        service,
        regex,
        patterns,
        allow_rich,
        mapper,
    )?;
    let by_id = jobs
        .into_iter()
        .map(|job| ((job.page, job.paragraph), job))
        .collect::<HashMap<_, _>>();
    let mut works = Vec::new();
    let mut tracking = stage::DocumentTracking::new(&page_lengths);
    let mut kind_offsets = HashMap::<stage::GroupKind, usize>::new();
    for batch in plans {
        let work_jobs = batch
            .paragraphs
            .iter()
            .filter_map(|id| by_id.get(&(id.page, id.index)).cloned())
            .collect::<Vec<_>>();
        let mut inputs = Vec::new();
        let mut json_items = Vec::new();
        let mut skipped_count = 0;
        let mut prepare_error = None;
        for job in &work_jobs {
            if let Some(error) = &job.missing_font_style {
                prepare_error = Some(error.key_error_message());
                break;
            }
            let Some(input) = &job.input else {
                skipped_count += 1;
                continue;
            };
            if input.text.chars().count() < settings.min_text_length {
                skipped_count += 1;
                continue;
            }
            let label = job.layout_label.clone();
            let hint = settings.formula_hints
                .then(|| ordinary::formula_hint(input))
                .flatten();
            inputs.push(input.text.clone());
            json_items.push((input.text.clone(), label, hint));
        }
        let serialized = stage::batch_json(&json_items, settings.formula_hints);
        let matching_text = json_items
            .iter()
            .map(|(input, _, _)| input.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let first = work_jobs.first();
        let last = work_jobs.last();
        let (title_value, local_title_value) = if batch.kind == stage::GroupKind::Page {
            (
                first.and_then(|job| job.title.as_ref()),
                last.and_then(|job| job.local_title.as_ref()),
            )
        } else {
            (cross_title.as_ref(), cross_recent.as_ref())
        };
        let title = title_value.map(|(id, text)| (id.as_str(), text.as_str()));
        let local_title = local_title_value.map(|(id, text)| (id.as_str(), text.as_str()));
        let prompt = stage::render_batch_prompt(
            &settings.roles,
            &settings.lang_out,
            &serialized,
            &matching_text,
            title,
            local_title,
            &settings.glossaries,
        );
        let title_context = title_value.cloned();
        let local_title_context = local_title_value.cloned();
        let group = if batch.kind == stage::GroupKind::Page {
            batch.paragraphs.first().map_or(0, |id| id.page)
        } else {
            let offset = kind_offsets.entry(batch.kind).or_default();
            let result = *offset;
            *offset += 1;
            result
        };
        if batch.kind != stage::GroupKind::Page {
            tracking.new_group(batch.kind, batch.paragraphs.len());
        }
        let admitted = Arc::new(AtomicBool::new(false));
        works.push(Work {
            batch,
            jobs: work_jobs,
            prompt,
            title_context,
            local_title_context,
            inputs,
            prepare_error,
            admitted,
            tracker_group: group,
            skipped_count,
        });
    }
    let mut schedule = Vec::new();
    schedule.push(ScheduledWork::Checkpoint); // process_cross_page_paragraph entry
    schedule.extend(
        works
            .iter()
            .filter(|work| work.batch.kind == stage::GroupKind::CrossPage)
            .cloned()
            .map(ScheduledWork::Batch),
    );
    for page in 0..page_lengths.len() {
        schedule.push(ScheduledWork::Checkpoint); // process_cross_column_paragraph entry
        schedule.extend(
            works
                .iter()
                .filter(|work| {
                    work.batch.kind == stage::GroupKind::CrossColumn
                        && work
                            .batch
                            .paragraphs
                            .first()
                            .is_some_and(|id| id.page == page)
                })
                .cloned()
                .map(ScheduledWork::Batch),
        );
    }
    for page in 0..page_lengths.len() {
        schedule.push(ScheduledWork::Checkpoint); // process_page entry
        schedule.extend(
            works
                .iter()
                .filter(|work| {
                    work.batch.kind == stage::GroupKind::Page
                        && work
                            .batch
                            .paragraphs
                            .first()
                            .is_some_and(|id| id.page == page)
                })
                .cloned()
                .map(ScheduledWork::Batch),
        );
    }
    let planned = works
        .iter()
        .flat_map(|work| work.batch.paragraphs.iter().copied())
        .collect::<HashSet<_>>();
    let pre_skipped = facts
        .iter()
        .enumerate()
        .flat_map(|(page, values)| {
            values
                .iter()
                .enumerate()
                .map(move |(index, value)| (page, index, value))
        })
        .filter(|(page, index, facts)| {
            facts.debug_id.is_some()
                && facts.unicode.is_some()
                && !planned.contains(&stage::ParagraphId {
                    page: *page,
                    index: *index,
                })
        })
        .count();
    Ok(RequestPlan {
        by_id,
        schedule,
        tracking,
        stage_total: stage::stage_total(&facts),
        pre_skipped,
    })
}

/// One paragraph to ask for again, alone: the answer in its batch was missing or broken.
pub struct Retry {
    pub job: ordinary::Job,
    pub input: ordinary_stage::TranslateInput,
    pub prompt: String,
    pub token_count: usize,
    tracker_kind: stage::GroupKind,
    tracker_group: usize,
    tracker_index: usize,
}

impl Retry {
    pub fn answered(self, text: String) -> Output {
        Output {
            job: self.job,
            input: self.input,
            text,
            fallback: true,
            fallback_prompt: Some(self.prompt),
            tracker_kind: self.tracker_kind,
            tracker_group: self.tracker_group,
            tracker_index: self.tracker_index,
        }
    }
}

/// The answer to one batch, taken apart.
#[derive(Default)]
pub struct Reading {
    pub outputs: Vec<Output>,
    pub retries: Vec<Retry>,
    /// Paragraphs that are done; those of `retries` are not.
    pub reported: u64,
    /// Good answers, answers to ask for again, answers read.
    pub counts: (usize, usize, usize),
}

/// `response`: the text of the answer and the same text as it came, or the error; `None` when there is none.
pub fn read_response(
    work: &Work,
    response: Option<Result<(String, Option<String>), (String, Option<String>)>>,
    settings: &PromptSettings,
    tracking: &mut stage::DocumentTracking,
) -> Reading {
    let (response, tracker_output, request_error) = match response {
        Some(Ok((value, tracker_output))) => (value, tracker_output, None),
        Some(Err((error, tracker_output))) => {
            (String::new(), tracker_output, Some(error))
        }
        None => (String::new(), None, None),
    };
    let parsed = stage::interpret_response(&response, &work.inputs, false);
    let outer_error = request_error.is_some() || parsed.error.is_some();
    let failed = if outer_error { work.inputs.len() } else { 0 };
    let mut reading = Reading {
        counts: (parsed.ok_count, parsed.fallback_count + failed, parsed.processed + failed),
        ..Default::default()
    };
    let group_index = work.tracker_group;
    let mut item_outputs = Vec::new();
    for item in parsed.items {
        item_outputs.push((item.id, item.output));
    }
    let llm_error = request_error.or(parsed.error);
    let fallback_errors = parsed.fallback_errors;
    let fallback_indices = if llm_error.is_some() {
        (0..work.inputs.len()).collect()
    } else {
        parsed.fallback_indices
    };
    let mut input_position = 0usize;
    for (tracker_index, id) in work.batch.paragraphs.iter().enumerate() {
        let Some(job) = work
            .jobs
            .iter()
            .find(|job| job.page == id.page && job.paragraph == id.index)
            .cloned()
        else {
            continue;
        };
        if job.missing_font_style.is_some() {
            break;
        }
        let Some(input) = job.input.clone() else {
            reading.reported += 1;
            continue;
        };
        if input.text.chars().count() < settings.min_text_length {
            let slot = match work.batch.kind {
                stage::GroupKind::Page => {
                    &mut tracking.page[id.page].paragraph[id.index]
                }
                stage::GroupKind::CrossPage => {
                    &mut tracking.cross_page[work.tracker_group].paragraph
                        [tracker_index]
                }
                stage::GroupKind::CrossColumn => {
                    &mut tracking.cross_column[work.tracker_group].paragraph
                        [tracker_index]
                }
            };
            slot.pdf_unicode = Some(job.text.clone());
            slot.input = Some(input.text.clone());
            slot.original_placeholders = input.original_tokens.clone();
            slot.placeholders = ordinary::tracking_placeholders(&input);
            reading.reported += 1;
            continue;
        }
        let pos = input_position;
        input_position += 1;
        let (tracker_kind, tracker_group) =
            if work.batch.kind == stage::GroupKind::Page {
                (work.batch.kind, id.page)
            } else {
                (work.batch.kind, group_index)
            };
        let slot = match tracker_kind {
            stage::GroupKind::Page => {
                &mut tracking.page[tracker_group].paragraph[id.index]
            }
            stage::GroupKind::CrossPage => {
                &mut tracking.cross_page[tracker_group].paragraph
                    [tracker_index]
            }
            stage::GroupKind::CrossColumn => {
                &mut tracking.cross_column[tracker_group].paragraph
                    [tracker_index]
            }
        };
        if slot.input.is_none() {
            slot.pdf_unicode = Some(job.text.clone());
            slot.input = Some(input.text.clone());
            slot.original_placeholders = input.original_tokens.clone();
            slot.placeholders = ordinary::tracking_placeholders(&input);
            slot.multi_paragraph_id = Some(work.batch.id);
            slot.multi_paragraph_index = Some(pos);
            let mut llm_tracker = ordinary_stage::LlmTracking {
                input: if work.prepare_error.is_some() {
                    String::new()
                } else {
                    work.prompt.clone()
                },
                output: tracker_output.clone().unwrap_or_default(),
                ..Default::default()
            };
            if let Some(error) = &llm_error {
                llm_tracker.has_error = true;
                llm_tracker.error_message =
                    format!("Error {error} during translation. try fallback");
                llm_tracker.fallback_to_translate = true;
            } else if let Some((_, error, full_match)) =
                fallback_errors.iter().find(|(index, _, _)| *index == pos)
            {
                llm_tracker.has_error = true;
                llm_tracker.error_message = error.clone();
                llm_tracker.placeholder_full_match = *full_match;
                llm_tracker.fallback_to_translate = true;
            } else if fallback_indices.contains(&pos) {
                llm_tracker.fallback_to_translate = true;
            }
            slot.llm_translate_trackers.push(llm_tracker);
        }
        let matching_outputs = item_outputs
            .iter()
            .filter(|(index, _)| *index == pos)
            .map(|(_, text)| text.clone())
            .collect::<Vec<_>>();
        for text in matching_outputs {
            reading.outputs.push(Output {
                job: job.clone(),
                input: input.clone(),
                text,
                fallback: false,
                fallback_prompt: None,
                tracker_kind,
                tracker_group,
                tracker_index,
            });
            reading.reported += 1;
        }
        let fallback_times = fallback_indices
            .iter()
            .filter(|index| **index == pos)
            .count();
        if fallback_times > 0 {
            slot.pdf_unicode = Some(job.tracker_unicode.clone());
            if let Some(fallback_input) = &job.fallback_input {
                slot.input = Some(fallback_input.text.clone());
                slot.original_placeholders = fallback_input.original_tokens.clone();
                slot.placeholders =
                    ordinary::tracking_placeholders(fallback_input);
            }
        }
        for _ in 0..fallback_times {
            let Some(request) =
                fallback_request(&job, settings.formula_hints, llm_error.is_some())
            else {
                reading.reported += 1;
                continue;
            };
            let text = request.text.clone();
            if text.chars().count() < settings.min_text_length {
                reading.reported += 1;
                continue;
            }
            let (fallback_title, fallback_local) = (
                work.title_context.as_ref(),
                work.local_title_context.as_ref(),
            );
            let context = ordinary_stage::context_block(
                fallback_title.map(|(id, t)| (id.as_str(), t.as_str())),
                fallback_local.map(|(id, t)| (id.as_str(), t.as_str())),
                request.formula_hint.as_deref(),
            );
            let prompt = ordinary_stage::render_prompt(
                &settings.roles,
                &settings.lang_out,
                &ordinary_stage::glossary_block(&text, &settings.glossaries),
                &context,
                &text,
            );
            reading.retries.push(Retry {
                job: job.clone(),
                input: request.input,
                prompt,
                token_count: request.paragraph_token_count,
                tracker_kind,
                tracker_group,
                tracker_index,
            });
        }
    }
    reading
}

/// Puts the answers into the document. `errors` holds the paragraphs whose second request failed.
pub fn finish(
    mut document: StylesAndFormulasIrDocument,
    by_id: &HashMap<(usize, usize), ordinary::Job>,
    outputs: Vec<Output>,
    errors: &HashMap<(usize, usize), String>,
    tracking: &mut stage::DocumentTracking,
    regex: &mut impl Regex,
    hallucination_ids: &[u64],
    min_length: usize,
) -> Result<TranslationIrDocument> {
    let mut applied_by_id: HashMap<(usize, usize), AppliedLlmParagraph> = HashMap::new();
    for output in outputs {
        let src_para = &document.pages()[output.job.page].paragraphs()[output.job.paragraph];
        let slot = match output.tracker_kind {
            stage::GroupKind::Page => {
                &mut tracking.page[output.tracker_group].paragraph[output.job.paragraph]
            }
            stage::GroupKind::CrossPage => {
                &mut tracking.cross_page[output.tracker_group].paragraph
                    [output.tracker_index]
            }
            stage::GroupKind::CrossColumn => {
                &mut tracking.cross_column[output.tracker_group].paragraph
                    [output.tracker_index]
            }
        };
        let applied = apply_llm_output(
            src_para,
            &output.input,
            &output.text,
            output.fallback,
            output.fallback_prompt,
            regex,
            hallucination_ids,
            slot,
        )?;
        applied_by_id.insert((output.job.page, output.job.paragraph), applied);
    }

    let sf_pages = std::mem::take(document.pages_mut());
    let mut tr_pages = Vec::with_capacity(sf_pages.len());
    for (page_idx, mut sf_page) in sf_pages.into_iter().enumerate() {
        let src_paragraphs = std::mem::take(sf_page.paragraphs_mut());
        let mut out_paragraphs: Vec<TranslationParagraph> =
            Vec::with_capacity(src_paragraphs.len());
        for (para_idx, mut src_para) in src_paragraphs.into_iter().enumerate() {
            let key = (page_idx, para_idx);
            if let Some(applied) = applied_by_id.remove(&key) {
                out_paragraphs.push(materialize_applied_paragraph(src_para, applied));
            } else if let Some(err) = errors.get(&key) {
                let outcome = build_passthrough_outcome(
                    src_para.content(),
                    PassthroughReason::Failed {
                        failure: TranslationFailureKind::TranslatorError {
                            path: TranslationPath::LlmOnly,
                            error: err.clone(),
                        },
                    },
                );
                let content =
                    ordinary::sf_content_to_tr_content(std::mem::take(src_para.content_mut()));
                out_paragraphs.push(src_para.into_translation(content, Vec::new(), outcome));
            } else {
                let job = by_id.get(&key);
                if job.is_some_and(|j| j.invisible_metadata) {
                    let outcome = build_passthrough_outcome(
                        src_para.content(),
                        PassthroughReason::InvisibleMetadata,
                    );
                    let content =
                        ordinary::sf_content_to_tr_content(std::mem::take(src_para.content_mut()));
                    out_paragraphs.push(src_para.into_translation(content, Vec::new(), outcome));
                    continue;
                }
                let skip_reason = if let Some(err) = job.and_then(|j| j.missing_font_style.as_ref())
                {
                    SkipTranslationReason::MissingFontStyle {
                        error: err.key_error_message(),
                    }
                } else if let Some(reason) = job.and_then(|j| j.ineligible_reason.clone()) {
                    SkipTranslationReason::NotEligible { reason }
                } else if let Some(j) = job.filter(|j| j.cid) {
                    let _ = j;
                    SkipTranslationReason::NotEligible {
                        reason: IneligibleReason::CidText,
                    }
                } else if let Some(j) = job {
                    SkipTranslationReason::NotEligible {
                        reason: IneligibleReason::BelowMinLength {
                            chars: j.text.chars().count(),
                            min_length,
                        },
                    }
                } else {
                    SkipTranslationReason::NotEligible {
                        reason: IneligibleReason::EmptyComposition,
                    }
                };
                let outcome = build_skipped_translation_outcome(src_para.content(), skip_reason);
                let content =
                    ordinary::sf_content_to_tr_content(std::mem::take(src_para.content_mut()));
                out_paragraphs.push(src_para.into_translation(content, Vec::new(), outcome));
            }
        }
        let xobjects = sf_page
            .xobjects()
            .iter()
            .cloned()
            .map(babeldoc_ir::StylesAndFormulasFormXobject::into_translation)
            .collect();
        let layouts = sf_page
            .layouts()
            .iter()
            .cloned()
            .map(babeldoc_ir::StylesAndFormulasLayoutRegion::into_translation)
            .collect();
        let debug_rectangles = sf_page
            .debug_rectangles()
            .iter()
            .cloned()
            .map(babeldoc_ir::StylesAndFormulasDebugRectangle::into_translation)
            .collect();
        let debug_labels = sf_page
            .debug_labels()
            .iter()
            .cloned()
            .map(babeldoc_ir::StylesAndFormulasDebugLabel::into_translation)
            .collect();
        let ungrouped_characters = sf_page
            .ungrouped_characters()
            .iter()
            .cloned()
            .map(ordinary::sf_char_to_tr_char)
            .collect();
        let curves = sf_page
            .curves()
            .iter()
            .cloned()
            .map(babeldoc_ir::StylesAndFormulasCurve::into_translation)
            .collect();
        let forms = sf_page
            .forms()
            .iter()
            .cloned()
            .map(babeldoc_ir::StylesAndFormulasFormInstance::into_translation)
            .collect();
        tr_pages.push(sf_page.into_translation(
            xobjects,
            layouts,
            debug_rectangles,
            debug_labels,
            out_paragraphs,
            ungrouped_characters,
            curves,
            forms,
        ));
    }
    Ok(document.into_translation(tr_pages))
}
