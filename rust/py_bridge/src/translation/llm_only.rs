//! Native LLM-only batch planner and translator bridge over `StylesAndFormulasIrDocument`.
use crate::{
    callbacks::{self, CancelFlag, ProgressError, PythonService, Recorder},
    font_mapper::FontMapperHandle,
    translation_service::TranslatorPoolPair,
};
use super::ordinary::{self as ordinary, PythonPlaceholders, RegexService};
use babeldoc_engine::translation::llm_only::{
    Output, PromptSettings, RequestPlan, ScheduledWork, finish, plan_requests, read_response, role_block,
};
use babeldoc_ir::{
    StylesAndFormulasIrDocument,
    TranslationIrDocument,
};
use babeldoc_pipeline_stages::{
    ProgressReporter,
    translation::{
        llm_only as stage,
        ordinary::{
            self as ordinary_stage, PlaceholderRegex,
        },
    },
};
use pyo3::{
    exceptions::PyTypeError,
    prelude::*,
    types::{PyDict, PyTuple},
};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

enum PoolBOutcome {
    Done(Option<Output>),
    PythonError {
        page: usize,
        paragraph: usize,
        message: String,
    },
}

fn py_error(error: impl std::fmt::Display) -> PyErr {
    pyo3::exceptions::PyRuntimeError::new_err(error.to_string())
}

fn request_args(
    py: Python<'_>,
    text: &str,
    count: usize,
    json_mode: bool,
) -> PyResult<(Py<PyTuple>, Py<PyDict>)> {
    let args = PyTuple::new(py, [text])?.unbind();
    let params = PyDict::new(py);
    params.set_item("paragraph_token_count", count)?;
    if json_mode {
        params.set_item("request_json_mode", true)?;
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("rate_limit_params", params)?;
    Ok((args, kwargs.unbind()))
}

/// Run a complete LLM-only stage on `StylesAndFormulasIrDocument -> TranslationIrDocument`.
#[allow(clippy::too_many_arguments)]
pub fn process(
    py: Python<'_>,
    document: StylesAndFormulasIrDocument,
    config: &Bound<'_, PyAny>,
    shared_context: &Bound<'_, PyAny>,
    mapper: &FontMapperHandle,
    dispatcher_a: Py<PyAny>,
    dispatcher_b: Py<PyAny>,
    translator_service: Py<PyAny>,
    flag: CancelFlag,
    monitor: Py<PyAny>,
) -> PyResult<(TranslationIrDocument, (usize, usize, usize))> {
    let _native_mapper = &mapper.mapper;
    let root = crate::shared_context::root_from_handle(shared_context)?;
    let translator = translator_service.bind(py).clone();
    translator.call_method0("probe_il_translator")?;
    let formula = ordinary::legacy_pattern(&translator, "get_formular_placeholder")?;
    let left = ordinary::legacy_pattern(&translator, "get_rich_text_left_placeholder")?;
    let right = ordinary::legacy_pattern(&translator, "get_rich_text_right_placeholder")?;
    let patterns = ordinary_stage::PlaceholderPatterns {
        formula,
        rich_left: left,
        rich_right: right,
    };
    let supports_llm = translator
        .call_method0("probe_il_translator")?
        .extract::<bool>()?;
    if !supports_llm {
        return Err(pyo3::exceptions::PyValueError::new_err(
            "LLM translator not supported",
        ));
    }
    let disable_rich = config
        .getattr("disable_rich_text_translate")?
        .extract::<bool>()?;
    let min_length = config.getattr("min_text_length")?.extract::<usize>()?;
    let workers = config
        .getattr("pool_max_workers")?
        .extract::<usize>()?
        .max(1);
    let lang = config.getattr("lang_out")?.extract::<String>()?;
    let custom = config
        .getattr("custom_system_prompt")
        .ok()
        .and_then(|v| v.extract::<String>().ok());
    let formula_hints = config
        .getattr("add_formula_placehold_hint")
        .and_then(|v| v.extract::<bool>())
        .unwrap_or(false);
    let auto_extract = config
        .getattr("auto_extract_glossary")
        .and_then(|v| v.extract::<bool>())
        .unwrap_or(false);
    let glossaries = root.get_glossaries_for_translation(auto_extract);
    let settings = PromptSettings {
        roles: role_block(custom.as_deref(), &lang),
        lang_out: lang,
        glossaries,
        formula_hints,
        min_text_length: min_length,
    };
    let mut regex = RegexService {
        service: translator.clone(),
    };
    let RequestPlan {
        by_id,
        schedule,
        tracking,
        stage_total,
        pre_skipped,
    } = plan_requests(
        &document,
        &root,
        &PythonPlaceholders(translator),
        &mut regex,
        &patterns,
        !disable_rich,
        &settings,
        &mapper.mapper,
    )
    .map_err(ordinary::to_python)?;
    let tracking_path = config
        .call_method1("get_working_file_path", ("translate_tracking.json",))?
        .str()?
        .to_str()?
        .to_owned();
    let write_tracking =
        config.getattr("debug")?.extract::<bool>()? || !config.getattr("working_dir")?.is_none();
    let recorder_a = Recorder::for_dispatcher(py, dispatcher_a.bind(py));
    let recorder_b = Recorder::for_dispatcher(py, dispatcher_b.bind(py));
    let a_service = PythonService {
        dispatcher: dispatcher_a,
        recorder: recorder_a,
    };
    let b_service = PythonService {
        dispatcher: dispatcher_b,
        recorder: recorder_b,
    };
    let pool_a = Arc::new(TranslatorPoolPair::new(
        a_service,
        stage::STAGE_NAME,
        workers,
        root.clone(),
    ));
    let pool_b = Arc::new(TranslatorPoolPair::new(
        b_service,
        stage::STAGE_NAME,
        workers,
        root,
    ));
    let translator_for_regex = translator_service.clone_ref(py);
    let counters = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    );
    let counters_out = counters.clone();
    let (outputs, pool_b_errors, mut result_tracking) =
        callbacks::run(py, workers, move |runtime, progress_run| {
            let progress = progress_run
                .start(
                    monitor,
                    stage::STAGE_NAME,
                    stage_total as u64,
                    Duration::from_millis(30),
                )
                .map_err(ProgressError::into_python)?;
            if pre_skipped > 0 {
                progress
                    .report(pre_skipped as u64, None)
                    .map_err(|error| error.into_python())?;
            }
            let mut result_tracking = tracking;
            let mut outputs = Vec::<Output>::new();
            let mut pool_b_errors = HashMap::<(usize, usize), String>::new();
            let run = runtime.block_on(async {
                // A jobs are all submitted and joined before B is drained; fallback
                // requests are submitted to their independent equal-capacity pool.
                let mut a_tasks = tokio::task::JoinSet::new();
                let mut b_tasks = tokio::task::JoinSet::new();
                let mut by_batch = Vec::new();
                for scheduled in schedule {
                    let work = match scheduled {
                        ScheduledWork::Checkpoint => {
                            flag.checkpoint()?;
                            continue;
                        }
                        ScheduledWork::Batch(work) => work,
                    };
                    if work.inputs.is_empty() {
                        if work.skipped_count > 0 {
                            progress
                                .report(work.skipped_count as u64, None)
                                .map_err(|e| e.into_python())?;
                        }
                        continue;
                    }
                    if let Some(error) = work.prepare_error.clone() {
                        work.admitted.store(true, Ordering::Release);
                        let prompt = work.prompt.clone();
                        let inputs = work.inputs.clone();
                        let id = by_batch.len();
                        a_tasks.spawn(async move {
                            Ok((id, prompt, inputs, Some(Err((error, None)))))
                        });
                        by_batch.push(work);
                        continue;
                    }
                    let admitted = Arc::clone(&work.admitted);
                    let req_flag = flag.clone();
                    let (args, kwargs) = Python::attach(|py| {
                        request_args(py, &work.prompt, work.batch.token_count, true)
                    })?;
                    let pool = Arc::clone(&pool_a);
                    let prompt = work.prompt.clone();
                    let batch = work.batch.clone();
                    let inputs = work.inputs.clone();
                    let id = by_batch.len();
                    a_tasks.spawn(async move {
                        let response = pool
                            .request(
                                "llm_translate",
                                format!("llm-only:{}", batch.id),
                                args,
                                Some(kwargs),
                                1_048_576 - batch.token_count as i64,
                                move || {
                                    if req_flag.is_cancelled() {
                                        return false;
                                    }
                                    admitted.store(true, Ordering::Release);
                                    true
                                },
                            )
                            .await;
                        let value = match response {
                            Ok(Some(value)) => {
                                let raw = Python::attach(|py| {
                                    value
                                        .bind(py)
                                        .str()
                                        .map(|value| value.to_string_lossy().into_owned())
                                });
                                match raw {
                                    Err(error) => {
                                        let message = Python::attach(|py| {
                                            error.value(py).str().map(|message| {
                                                message.to_string_lossy().into_owned()
                                            })
                                        })
                                        .unwrap_or_else(|_| {
                                            "translator response conversion failed".into()
                                        });
                                        Err((message, None))
                                    }
                                    Ok(raw) => {
                                        match Python::attach(|py| -> PyResult<_> {
                                            value
                                                .bind(py)
                                                .call_method0("strip")?
                                                .extract::<String>()
                                                .map_err(Into::into)
                                        }) {
                                            Ok(value) => Ok((value, Some(raw))),
                                            Err(error) => {
                                                let message = Python::attach(|py| {
                                                    error.value(py).str().map(|message| {
                                                        message.to_string_lossy().into_owned()
                                                    })
                                                })
                                                .unwrap_or_else(|_| {
                                                    "translator response strip failed".into()
                                                });
                                                Err((message, Some(raw)))
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(None) => return Ok((id, prompt, inputs, None)),
                            Err(crate::callbacks::CallbackError::Python(error)) => {
                                let message = Python::attach(|py| {
                                    error
                                        .value(py)
                                        .str()
                                        .map(|message| message.to_string_lossy().into_owned())
                                })
                                .unwrap_or_else(|_| "translator request failed".into());
                                return Ok((id, prompt, inputs, Some(Err((message, None)))));
                            }
                            Err(crate::callbacks::CallbackError::Bridge(error)) => {
                                return Err(py_error(error));
                            }
                        };
                        Ok((id, prompt, inputs, Some(value)))
                    });
                    by_batch.push(work);
                }
                while let Some(joined) = a_tasks.join_next().await {
                    let (batch_index, _prompt, _inputs, response) =
                        joined.map_err(py_error)??;
                    let work = &by_batch[batch_index];
                    if !work.admitted.load(Ordering::Acquire) {
                        continue;
                    }
                    let reading = read_response(work, response, &settings, &mut result_tracking);
                    counters_out.0.fetch_add(reading.counts.0, Ordering::Relaxed);
                    counters_out.1.fetch_add(reading.counts.1, Ordering::Relaxed);
                    counters_out.2.fetch_add(reading.counts.2, Ordering::Relaxed);
                    outputs.extend(reading.outputs);
                    if reading.reported > 0 {
                        progress
                            .report(reading.reported, None)
                            .map_err(|e| e.into_python())?;
                    }
                    for retry in reading.retries {
                        let fallback_token_count = retry.token_count;
                        let (args, kwargs) = Python::attach(|py| {
                            request_args(py, &retry.prompt, fallback_token_count, false)
                        })?;
                        let pool = Arc::clone(&pool_b);
                        let flag = flag.clone();
                        let p = progress.clone();
                        let job_id = format!("fallback:{}:{}", retry.job.page, retry.job.paragraph);
                        b_tasks.spawn(async move {
                            let response = pool
                                .request(
                                    "llm_translate",
                                    job_id,
                                    args,
                                    Some(kwargs),
                                    1_048_576 - fallback_token_count as i64,
                                    move || !flag.is_cancelled(),
                                )
                                .await;
                            match response {
                                Ok(Some(value)) => {
                                    let text = Python::attach(|py| {
                                        value.bind(py).extract::<String>().map_err(|_| {
                                            PyTypeError::new_err(
                                                "fallback llm_translate response must be a string",
                                            )
                                        })
                                    })?;
                                    p.report(1, None).map_err(|e| e.into_python())?;
                                    Ok(PoolBOutcome::Done(Some(retry.answered(text))))
                                }
                                Ok(None) => Ok(PoolBOutcome::Done(None)),
                                Err(crate::callbacks::CallbackError::Python(err)) => {
                                    babeldoc_ir::known_wrong!(
                                        id = "H1-pool-b-silent",
                                        stage = "Translation",
                                        summary = "Catches fallback pool_b Python translator exceptions into TranslatorError passthrough without adding a ContentFilterHint or failing the stage",
                                        stage2_note = "Surface pool_b TranslatorError outcomes to callers/readers instead of silent source passthrough in M4",
                                    );
                                    Ok(PoolBOutcome::PythonError {
                                        page: retry.job.page,
                                        paragraph: retry.job.paragraph,
                                        message: err.to_string(),
                                    })
                                }
                                Err(crate::callbacks::CallbackError::Bridge(error)) => {
                                    Err(py_error(error))
                                }
                            }
                        });
                    }
                }
                while let Some(joined) = b_tasks.join_next().await {
                    match joined.map_err(py_error)?? {
                        PoolBOutcome::Done(Some(output)) => outputs.push(output),
                        PoolBOutcome::Done(None) => {}
                        PoolBOutcome::PythonError {
                            page,
                            paragraph,
                            message,
                        } => {
                            pool_b_errors.insert((page, paragraph), message);
                        }
                    }
                }
                Ok::<_, PyErr>((outputs, pool_b_errors))
            });
            match run {
                Ok((outputs, pool_b_errors)) => {
                    progress.end(None).map_err(ProgressError::into_python)?;
                    Ok((outputs, pool_b_errors, result_tracking))
                }
                Err(error) => {
                    let _ = progress.end(None);
                    Err(error)
                }
            }
        })?;

    let hallucination_ids = Python::attach(|py| -> PyResult<Vec<u64>> {
        let mut regex = RegexService {
            service: translator_for_regex.bind(py).clone(),
        };
        [
            patterns.formula.as_str(),
            patterns.rich_left.as_str(),
            patterns.rich_right.as_str(),
        ]
        .into_iter()
        .map(|pattern| regex.compile(pattern, true).map_err(ordinary::to_python))
        .collect()
    })?;

    let tr_doc = Python::attach(|py| {
        let mut regex = RegexService {
            service: translator_for_regex.bind(py).clone(),
        };
        finish(
            document,
            &by_id,
            outputs,
            &pool_b_errors,
            &mut result_tracking,
            &mut regex,
            &hallucination_ids,
            min_length,
        )
        .map_err(ordinary::to_python)
    })?;

    if write_tracking {
        if let Some(parent) = std::path::Path::new(&tracking_path).parent() {
            std::fs::create_dir_all(parent).map_err(py_error)?;
        }
        std::fs::write(&tracking_path, result_tracking.to_json()).map_err(py_error)?;
    }
    Ok((
        tr_doc,
        (
            counters.0.load(Ordering::Relaxed),
            counters.1.load(Ordering::Relaxed),
            counters.2.load(Ordering::Relaxed),
        ),
    ))
}

