//! Ordinary paragraph translation over `StylesAndFormulasIrDocument -> TranslationIrDocument`.
use crate::{
    callbacks::{self, CancelFlag, ProgressError, PythonProgress, PythonService, Recorder},
    font_mapper::FontMapperHandle,
    translation_service::TranslatorPoolPair,
};
pub(crate) use babeldoc_engine::translation::paragraphs::*;
use babeldoc_engine::translation::Placeholders;
use babeldoc_ir::{
    BoundingBox, CharacterStyle, GraphicOp, IneligibleReason, ParagraphId, PassthroughReason, SkipTranslationReason,
    StylesAndFormulasIrDocument, TranslationIrDocument,
    TranslationParagraph, TranslationPath,
    push_graphic_ops,
};
use babeldoc_pipeline_stages::translation::ordinary::{
    self as stage, PlaceholderRegex, build_content_filter_hint_paragraph,
    build_passthrough_outcome, build_skipped_translation_outcome, build_translated_outcome,
    classify_passthrough_reason,
};
use babeldoc_pipeline_stages::ProgressReporter;
use pyo3::{
    exceptions::{PyRuntimeError, PyTypeError},
    prelude::*,
    types::{PyDict, PyTuple},
};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::oneshot;

pub(crate) struct RegexService<'py> {
    pub(crate) service: Bound<'py, PyAny>,
}

impl stage::PlaceholderRegex for RegexService<'_> {
    type Error = anyhow::Error;

    fn compile(&mut self, pattern: &str, ignore_case: bool) -> anyhow::Result<u64> {
        let flags = if ignore_case { 2 } else { 0 };
        Ok(self
            .service
            .call_method1("regex_compile", (pattern, flags))?
            .extract()?)
    }

    fn matches(&mut self, pattern: u64, text: &str) -> anyhow::Result<bool> {
        Ok(!self
            .service
            .call_method1("regex_match", (pattern, text))?
            .is_none())
    }

    fn find_all(&mut self, pattern: u64, text: &str) -> anyhow::Result<Vec<stage::RegexMatch>> {
        let values = self
            .service
            .call_method1("regex_finditer", (pattern, text))?;
        values
            .try_iter()?
            .map(|item| {
                let item = item?;
                let spans = item
                    .try_iter()?
                    .map(|span| {
                        let span = span?.cast_into::<PyTuple>()?;
                        let start = span.get_item(0)?.extract::<i64>()?;
                        let end = span.get_item(1)?.extract::<i64>()?;
                        Ok(if start < 0 || end < 0 {
                            None
                        } else {
                            Some((start as usize, end as usize))
                        })
                    })
                    .collect::<PyResult<Vec<_>>>()?;
                let Some((start, end)) = spans.first().and_then(|span| *span) else {
                    return Err(PyTypeError::new_err(
                        "Python regex returned no group zero span",
                    ));
                };
                let full = text.chars().skip(start).take(end - start).collect();
                Ok(stage::RegexMatch {
                    full,
                    start,
                    end,
                    groups: spans.into_iter().skip(1).collect(),
                })
            })
            .collect::<PyResult<_>>()
            .map_err(Into::into)
    }
}

/// The translator object, asked for its placeholders.
pub(crate) struct PythonPlaceholders<'py>(pub(crate) Bound<'py, PyAny>);

impl Placeholders for PythonPlaceholders<'_> {
    fn placeholder(&self, method: &str, id: &str) -> anyhow::Result<(String, String)> {
        Ok(placeholder_result(&self.0, method, id)?)
    }
}

/// A Python exception raised inside the engine comes out as it went in.
pub(crate) fn to_python(error: anyhow::Error) -> PyErr {
    error.downcast::<PyErr>().unwrap_or_else(access)
}

fn access(error: impl std::fmt::Display) -> PyErr {
    PyRuntimeError::new_err(error.to_string())
}

fn placeholder_result(
    service: &Bound<'_, PyAny>,
    method: &str,
    id: &str,
) -> PyResult<(String, String)> {
    let value = service.call_method1(method, (id,))?;
    if let Ok(tuple) = value.cast::<PyTuple>() {
        Ok((tuple.get_item(0)?.extract()?, tuple.get_item(1)?.extract()?))
    } else {
        let token = value.extract::<String>()?;
        let pattern: String = service
            .py()
            .import("re")?
            .call_method1("escape", (&token,))?
            .extract()?;
        Ok((token, pattern))
    }
}

pub(crate) fn legacy_pattern(service: &Bound<'_, PyAny>, method: &str) -> PyResult<String> {
    let value = service.call_method1(method, (r"\d+",))?;
    if let Ok(tuple) = value.cast::<PyTuple>() {
        tuple.get_item(1)?.extract()
    } else {
        let template = value.extract::<String>()?;
        if template.chars().nth(1).is_none() {
            return Err(pyo3::exceptions::PyIndexError::new_err(
                "string index out of range",
            ));
        }
        let re = service.py().import("re")?;
        let escaped_template: String = re.call_method1("escape", (&template,))?.extract()?;
        let escaped_id: String = re.call_method1("escape", (r"\d+",))?.extract()?;
        Ok(escaped_template.replacen(&escaped_id, r"\d+", 1))
    }
}

#[allow(clippy::too_many_arguments)]
pub fn process(
    py: Python<'_>,
    mut document: StylesAndFormulasIrDocument,
    config: &Bound<'_, PyAny>,
    shared_context: &Bound<'_, PyAny>,
    mapper: &FontMapperHandle,
    dispatcher: Py<PyAny>,
    translator_service: Py<PyAny>,
    flag: CancelFlag,
    monitor: Py<PyAny>,
) -> PyResult<TranslationIrDocument> {
    let _native_font_mapper = &mapper.mapper;
    let root = crate::shared_context::root_from_handle(shared_context)?;
    let translator = translator_service.bind(py).clone();
    let supports_llm = translator
        .call_method0("probe_il_translator")?
        .extract::<bool>()?;
    let disable_rich = config
        .getattr("disable_rich_text_translate")?
        .extract::<bool>()?;
    let allow_rich = supports_llm && !disable_rich;
    let mut regex = RegexService {
        service: translator.clone(),
    };
    let formula_pattern = legacy_pattern(&translator, "get_formular_placeholder")?;
    let left_pattern = legacy_pattern(&translator, "get_rich_text_left_placeholder")?;
    let right_pattern = legacy_pattern(&translator, "get_rich_text_right_placeholder")?;
    let patterns = stage::PlaceholderPatterns {
        formula: formula_pattern,
        rich_left: left_pattern,
        rich_right: right_pattern,
    };
    let hallucination_ids = [
        regex.compile(&patterns.formula, true).map_err(to_python)?,
        regex.compile(&patterns.rich_left, true).map_err(to_python)?,
        regex.compile(&patterns.rich_right, true).map_err(to_python)?,
    ];
    let min_length = config.getattr("min_text_length")?.extract::<usize>()?;
    let (jobs, page_lengths, total) = collect(
        &document,
        &root,
        &PythonPlaceholders(translator.clone()),
        &mut regex,
        &patterns,
        allow_rich,
        min_length,
        false,
        &mapper.mapper,
    )
    .map_err(to_python)?;
    let workers = config
        .getattr("pool_max_workers")?
        .extract::<usize>()?
        .max(1);
    let lang_out = config.getattr("lang_out")?.extract::<String>()?;
    let custom_prompt = config
        .getattr("custom_system_prompt")
        .ok()
        .and_then(|v| v.extract::<String>().ok());
    let add_formula_hint = config
        .getattr("add_formula_placehold_hint")
        .and_then(|value| value.extract::<bool>())
        .unwrap_or(false);
    let auto_extract = config
        .getattr("auto_extract_glossary")?
        .extract::<bool>()
        .unwrap_or(false);
    let tracking_path = config
        .call_method1("get_working_file_path", ("translate_tracking.json",))?
        .str()?
        .to_str()?
        .to_owned();
    let write_tracking =
        config.getattr("debug")?.extract::<bool>()? || !config.getattr("working_dir")?.is_none();
    let glossaries = root.get_glossaries_for_translation(auto_extract);
    let roles = stage::role_block(custom_prompt.as_deref(), &lang_out);
    let regex_service_for_parse = translator_service.clone_ref(py);
    let recorder = Recorder::for_dispatcher(py, dispatcher.bind(py));
    let service = PythonService {
        dispatcher,
        recorder,
    };
    let pool = Arc::new(TranslatorPoolPair::new(
        service,
        stage::STAGE_NAME,
        workers,
        root,
    ));

    let mut job_meta: HashMap<(usize, usize), Job> = HashMap::new();
    for job in &jobs {
        job_meta.insert((job.page, job.paragraph), job.clone());
    }

    let (translated, tracking) = callbacks::run(py, workers, move |runtime, progress_run| {
        let progress = progress_run
            .start(
                monitor,
                stage::STAGE_NAME,
                total as u64,
                Duration::from_millis(30),
            )
            .map_err(ProgressError::into_python)?;
        let result = runtime.block_on(async {
            let mut tasks = tokio::task::JoinSet::new();
            let mut tracking = stage::TranslationTracking {
                page: page_lengths
                    .iter()
                    .map(|count| stage::PageTracking {
                        paragraph: vec![stage::ParagraphTracking::default(); *count],
                    })
                    .collect(),
            };
            let mut page_error = None;
            let mut current_page = None;
            let mut submitted = 0usize;
            let mut translated = Vec::new();
            let mut admitted_tracking = Vec::new();
            for job in jobs {
                if current_page != Some(job.page) {
                    current_page = Some(job.page);
                    if let Err(error) = flag.checkpoint() {
                        page_error = Some(error);
                        break;
                    }
                }
                let page = job.page;
                let slot = &mut tracking.page[page].paragraph[job.paragraph];
                if job.missing_font_style.is_some() {
                    progress.report(1, None).map_err(|e| e.into_python())?;
                    continue;
                }
                if !job.eligible {
                    progress.report(1, None).map_err(|e| e.into_python())?;
                    continue;
                }
                let input = job
                    .input
                    .as_ref()
                    .expect("eligible job has a translate input");
                if input.text.chars().count() < min_length {
                    slot.pdf_unicode = Some(job.text.clone());
                    slot.input = Some(input.text.clone());
                    slot.original_placeholders = input.original_tokens.clone();
                    slot.placeholders = tracking_placeholders(input);
                    progress.report(1, None).map_err(|e| e.into_python())?;
                    continue;
                }
                let admitted = Arc::new(AtomicBool::new(false));
                admitted_tracking.push((
                    job.page,
                    job.paragraph,
                    job.text.clone(),
                    input.text.clone(),
                    input.original_tokens.clone(),
                    tracking_placeholders(input),
                    Arc::clone(&admitted),
                ));
                slot.llm_translate_trackers
                    .push(stage::LlmTracking::default());
                if supports_llm {
                    let context = stage::context_block(
                        job.title
                            .as_ref()
                            .map(|(id, text)| (id.as_str(), text.as_str())),
                        job.local_title
                            .as_ref()
                            .map(|(id, text)| (id.as_str(), text.as_str())),
                        add_formula_hint
                            .then(|| formula_hint(input))
                            .flatten()
                            .as_deref(),
                    );
                    let prompt = stage::render_prompt(
                        &roles,
                        &lang_out,
                        &stage::glossary_block(&input.text, &glossaries),
                        &context,
                        &input.text,
                    );
                    if let Some(track) = slot.llm_translate_trackers.last_mut() {
                        track.input = prompt.clone();
                    }
                    let admitted = spawn_request(
                        &mut tasks,
                        Arc::clone(&pool),
                        job,
                        prompt,
                        true,
                        flag.clone(),
                        progress.clone(),
                        admitted,
                    );
                    submitted += 1;
                    if submitted <= workers {
                        let _ = admitted.await;
                    }
                    tokio::task::yield_now().await;
                } else {
                    let admitted = spawn_request(
                        &mut tasks,
                        Arc::clone(&pool),
                        job.clone(),
                        input.text.clone(),
                        false,
                        flag.clone(),
                        progress.clone(),
                        admitted,
                    );
                    submitted += 1;
                    if submitted <= workers {
                        let _ = admitted.await;
                    }
                    tokio::task::yield_now().await;
                }
            }
            while let Some(joined) = tasks.join_next().await {
                match joined {
                    Ok(Ok(Some((job, response, content_filter)))) => {
                        translated.push((job, response, content_filter))
                    }
                    Ok(Ok(None)) => continue,
                    Ok(Err(error)) => return Err(error),
                    Err(error) => return Err(PyRuntimeError::new_err(error.to_string())),
                }
            }
            for (page, paragraph, pdf_unicode, input, originals, placeholders, admitted) in
                admitted_tracking
            {
                if admitted.load(Ordering::Acquire) {
                    let slot = &mut tracking.page[page].paragraph[paragraph];
                    slot.pdf_unicode = Some(pdf_unicode);
                    slot.input = Some(input);
                    slot.original_placeholders = originals;
                    slot.placeholders = placeholders;
                }
            }
            if let Some(error) = page_error {
                return Err(error);
            }
            Ok((translated, tracking))
        });
        match result {
            Ok((translated, tracking)) => {
                progress.end(None).map_err(ProgressError::into_python)?;
                Ok((translated, tracking))
            }
            Err(error) => {
                let _ = progress.end(None);
                Err(error)
            }
        }
    })?;

    enum AppliedOutcome {
        ContentFilter,
        Response(PyResult<String>),
    }
    let mut response_by_id: HashMap<(usize, usize), AppliedOutcome> = HashMap::new();
    for (job, response, content_filter) in translated {
        response_by_id.insert(
            (job.page, job.paragraph),
            if content_filter {
                AppliedOutcome::ContentFilter
            } else {
                AppliedOutcome::Response(response)
            },
        );
    }

    let mut tracking = tracking;
    let mut graphic_ops = std::mem::take(document.graphic_ops_mut());
    let mut graphic_states = std::mem::take(document.graphic_states_mut());
    let sf_pages = std::mem::take(document.pages_mut());
    let mut tr_pages = Vec::with_capacity(sf_pages.len());

    for (page_idx, mut sf_page) in sf_pages.into_iter().enumerate() {
        let mut next_para_id = sf_page
            .paragraphs()
            .iter()
            .map(|p| p.id().0)
            .max()
            .map_or(0, |m| m + 1);
        let mut styles = sf_page.styles().clone();
        let src_paragraphs = std::mem::take(sf_page.paragraphs_mut());
        let mut out_paragraphs: Vec<TranslationParagraph> = Vec::with_capacity(src_paragraphs.len());
        let mut hint_paragraphs: Vec<TranslationParagraph> = Vec::new();

        for (para_idx, mut src_para) in src_paragraphs.into_iter().enumerate() {
            let key = (page_idx, para_idx);
            let job = job_meta.get(&key);
            match response_by_id.remove(&key) {
                Some(AppliedOutcome::ContentFilter) => {
                    let original_box = src_para.bounding_box().ok_or_else(|| {
                        PyRuntimeError::new_err("content-filtered paragraph has no box")
                    })?;
                    let hint_box = BoundingBox {
                        x: original_box.x,
                        y: original_box.y2,
                        x2: original_box.x2,
                        y2: original_box.y2 + 1.1,
                    };
                    let gs_id = push_graphic_ops(
                        &mut graphic_ops,
                        &mut graphic_states,
                        [GraphicOp::FillGray(0.8), GraphicOp::StrokeGray(0.8)],
                    );
                    let hint_style_id = styles.push(CharacterStyle {
                        graphic_state: gs_id,
                        font_key: Some("base".into()),
                        font_size: Some(1.0),
                    });
                    let hint_id = ParagraphId(next_para_id);
                    next_para_id += 1;
                    hint_paragraphs.push(build_content_filter_hint_paragraph(
                        hint_id,
                        *src_para.id(),
                        Some(hint_box),
                        hint_style_id,
                    ));
                    let outcome = build_passthrough_outcome(
                        src_para.content(),
                        PassthroughReason::Failed {
                            failure: babeldoc_ir::TranslationFailureKind::ContentFilter {
                                hint_paragraph_id: Some(hint_id),
                            },
                        },
                    );
                    let content = sf_content_to_tr_content(std::mem::take(src_para.content_mut()));
                    out_paragraphs.push(src_para.into_translation(content, Vec::new(), outcome));
                }
                Some(AppliedOutcome::Response(Ok(raw_text))) => {
                    let text = stage::normalize_response_punctuation(&raw_text);
                    if let Some(input) = job.and_then(|j| j.input.as_ref()) {
                        let translation_unchanged = response_matches_input(&text, &input.text);
                        let built = parse_and_build_llm_output(
                            src_para.content(),
                            *src_para.style(),
                            input,
                            &raw_text,
                            &mut RegexService {
                                service: regex_service_for_parse.bind(py).clone(),
                            },
                            &hallucination_ids,
                        )
                        .map_err(to_python)?;
                        let placeholder_full_match = built.full_match;
                        let removed = built.removed;
                        let passthrough_reason = classify_passthrough_reason(
                            &built.content,
                            translation_unchanged,
                            TranslationPath::Ordinary,
                        );
                        if let Some(slot) = tracking
                            .page
                            .get_mut(page_idx)
                            .and_then(|p| p.paragraph.get_mut(para_idx))
                        {
                            slot.output = Some(text.clone());
                            slot.removed_hallucinated_placeholders = removed;
                            if let Some(last) = slot.llm_translate_trackers.last_mut() {
                                if supports_llm {
                                    last.output = text.clone();
                                }
                                last.placeholder_full_match =
                                    placeholder_full_match || translation_unchanged;
                            }
                        }
                        if let Some(reason) = passthrough_reason {
                            let outcome = build_passthrough_outcome(src_para.content(), reason);
                            let content =
                                sf_content_to_tr_content(std::mem::take(src_para.content_mut()));
                            out_paragraphs.push(src_para.into_translation(
                                content,
                                Vec::new(),
                                outcome,
                            ));
                        } else {
                            let outcome = build_translated_outcome(
                                src_para.content(),
                                &built.content,
                                TranslationPath::Ordinary,
                            );
                            let source_content =
                                sf_content_to_tr_content(std::mem::take(src_para.content_mut()));
                            let mut tr_para = src_para.into_translation(
                                built.content,
                                source_content,
                                outcome,
                            );
                            tr_para.set_unicode(Some(text));
                            out_paragraphs.push(tr_para);
                        }
                    } else {
                        let outcome = build_passthrough_outcome(
                            src_para.content(),
                            PassthroughReason::ReturnedUnchanged,
                        );
                        let content =
                            sf_content_to_tr_content(std::mem::take(src_para.content_mut()));
                        out_paragraphs.push(src_para.into_translation(
                            content,
                            Vec::new(),
                            outcome,
                        ));
                    }
                }
                Some(AppliedOutcome::Response(Err(err))) => {
                    let outcome = build_passthrough_outcome(
                        src_para.content(),
                        PassthroughReason::Failed {
                            failure: babeldoc_ir::TranslationFailureKind::TranslatorError {
                                path: TranslationPath::Ordinary,
                                error: err.to_string(),
                            },
                        },
                    );
                    let content = sf_content_to_tr_content(std::mem::take(src_para.content_mut()));
                    out_paragraphs.push(src_para.into_translation(content, Vec::new(), outcome));
                }
                None => {
                    if job.is_some_and(|j| j.invisible_metadata) {
                        let outcome = build_passthrough_outcome(
                            src_para.content(),
                            PassthroughReason::InvisibleMetadata,
                        );
                        let content =
                            sf_content_to_tr_content(std::mem::take(src_para.content_mut()));
                        out_paragraphs.push(src_para.into_translation(content, Vec::new(), outcome));
                        continue;
                    }
                    let skip_reason = if let Some(err) =
                        job.and_then(|j| j.missing_font_style.as_ref())
                    {
                        SkipTranslationReason::MissingFontStyle {
                            error: err.key_error_message(),
                        }
                    } else if let Some(reason) = job.and_then(|j| j.ineligible_reason.clone()) {
                        SkipTranslationReason::NotEligible { reason }
                    } else if let Some(input) = job.and_then(|j| j.input.as_ref()) {
                        SkipTranslationReason::NotEligible {
                            reason: IneligibleReason::BelowMinLength {
                                chars: input.text.chars().count(),
                                min_length,
                            },
                        }
                    } else {
                        SkipTranslationReason::NotEligible {
                            reason: IneligibleReason::EmptyComposition,
                        }
                    };
                    let outcome =
                        build_skipped_translation_outcome(src_para.content(), skip_reason);
                    let content = sf_content_to_tr_content(std::mem::take(src_para.content_mut()));
                    out_paragraphs.push(src_para.into_translation(content, Vec::new(), outcome));
                }
            }
        }
        out_paragraphs.extend(hint_paragraphs);
        *sf_page.styles_mut() = styles;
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
            .map(sf_char_to_tr_char)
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

    if write_tracking {
        if let Some(parent) = std::path::Path::new(&tracking_path).parent() {
            std::fs::create_dir_all(parent).map_err(access)?;
        }
        std::fs::write(&tracking_path, tracking.to_json()).map_err(access)?;
    }

    document.set_graphic_ops(graphic_ops);
    document.set_graphic_states(graphic_states);
    Ok(document.into_translation(tr_pages))
}


fn spawn_request(
    tasks: &mut tokio::task::JoinSet<PyResult<Option<(Job, PyResult<String>, bool)>>>,
    pool: Arc<TranslatorPoolPair>,
    job: Job,
    input: String,
    llm: bool,
    flag: CancelFlag,
    progress: PythonProgress,
    recorded: Arc<AtomicBool>,
) -> oneshot::Receiver<()> {
    let (admitted_tx, admitted_rx) = oneshot::channel();
    tasks.spawn(async move {
        let method = if llm { "llm_translate" } else { "translate" };
        let (args, kwargs) = Python::attach(|py| -> PyResult<_> {
            let args = PyTuple::new(py, [input.clone()])?.unbind();
            let params = PyDict::new(py);
            params.set_item("paragraph_token_count", job.token_count)?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("rate_limit_params", params)?;
            Ok((args, kwargs.unbind()))
        })?;
        let priority = 1_048_576 - job.token_count as i64;
        let request_flag = flag.clone();
        let response = pool
            .request(
                method,
                format!("translate:{}:{}", job.page, job.paragraph),
                args,
                Some(kwargs),
                priority,
                move || {
                    let _ = admitted_tx.send(());
                    let allowed = !request_flag.is_cancelled();
                    if allowed {
                        recorded.store(true, Ordering::Release);
                    }
                    allowed
                },
            )
            .await;
        match response {
            Ok(Some(value)) => {
                progress
                    .report(1, None)
                    .map_err(|error| error.into_python())?;
                let result = Python::attach(|py| {
                    value
                        .bind(py)
                        .extract::<String>()
                        .map_err(|_| PyTypeError::new_err("translation response must be a string"))
                });
                Ok(Some((job, result, false)))
            }
            Ok(None) => Ok(None),
            Err(crate::callbacks::CallbackError::Python(error)) => {
                progress
                    .report(1, None)
                    .map_err(|error| error.into_python())?;
                let is_content_filter = Python::attach(|py| -> PyResult<bool> {
                    let class = py
                        .import("babeldoc.babeldoc_exception.BabelDOCException")?
                        .getattr("ContentFilterError")?;
                    Ok(error.is_instance(py, &class))
                })?;
                Ok(Some((job, Err(error), is_content_filter)))
            }
            Err(crate::callbacks::CallbackError::Bridge(message)) => {
                Err(crate::callbacks::BridgeError::new_err(message))
            }
        }
    });
    admitted_rx
}
