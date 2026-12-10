//! PyO3 bindings for `placekit-core`.
//!
//! This module is deliberately thin. All protocol logic lives in the
//! `placekit-core` crate; this layer only converts arguments (request bodies
//! arrive as dicts and are deserialized into the core's typed request
//! structs, so validation stays in Rust), runs the core's async futures on a
//! Tokio runtime owned by this layer for both the sync and async Python
//! APIs, and translates core errors into the `PlacesError` exception defined
//! here. The Python package re-exports a friendlier exception hierarchy
//! built on top of the `kind` attribute this layer sets.
//!
//! The runtime is process wide but fork aware. A runtime built
//! before a fork is dead in the child because its worker threads do
//! not survive the fork. These bindings therefore keep their own
//! runtime, keyed by the process id it was built under. The first
//! call a forked child makes builds a fresh runtime for its own
//! process id, and the dead parent runtime is leaked rather than
//! dropped, so no shutdown machinery ever runs against threads that
//! no longer exist.
//!
//! One exception stands against that promise. The runtime slot is
//! guarded by a mutex, and a fork that lands while another thread
//! holds the lock leaves the child holding a lock whose owner does
//! not exist in the child. The lock is not poisoned and the child
//! cannot release it, so a fork inside the first runtime build, or
//! inside a client rebuild that takes the same lock, can leave the
//! child's first call waiting on a lock nobody will release.
//! Forking while a build is in flight is outside the supported
//! envelope.
//!
//! An async call spawns its core future onto that runtime and hands
//! the Python layer a call handle. The future completes into Rust
//! state only, and the Python layer collects the stored result from
//! its own event loop thread. No runtime worker thread ever touches
//! a Python object. Round 30 removed the `pyo3-async-runtimes`
//! bridge from this path after its per call completion tasks were
//! shown to crash processes during interpreter exit. The bridge
//! finished every call by taking the GIL on a worker thread and
//! delivering the result through the event loop from there, and at
//! exit that machinery was still entangled with the interpreter
//! while finalization dismantled it.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::FutureExt;
use placekit_core::models::{
    AutocompleteRequest, NearbySearchRequest, PhotoMedia, TextSearchRequest,
};
use placekit_core::{Client as CoreClient, ComponentData, Error as CoreError, FieldMask};
use pyo3::create_exception;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyBytes, PyDict, PyList, PyTuple};
use serde_json::Value;

create_exception!(
    _placekit,
    PlacesError,
    pyo3::exceptions::PyException,
    "Base exception raised by the Rust core. Carries `kind`, `status_code` and `google_status` attributes."
);

/// The process wide Tokio runtime, paired with the process id it was
/// built under. One runtime serves every client in a process for the
/// life of that process. A forked child inherits the slot but not the
/// worker threads, so the first access under a new process id builds
/// a replacement and leaks the dead runtime instead of dropping it.
static PROCESS_RUNTIME: Mutex<Option<(u32, Arc<tokio::runtime::Runtime>)>> = Mutex::new(None);

/// The text of a panic payload, for error messages that must name
/// what panicked. Panics raised by Rust code carry a string payload;
/// anything else is reported as carrying no message.
fn panic_payload_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "a panic with no message payload".to_owned()
    }
}

/// The typed error a runtime panic surfaces as (Round 23). A panic
/// from the runtime machinery is a transport side failure with no
/// HTTP response behind it, so it takes the network class, and its
/// message names the panic payload the caller would otherwise never
/// see.
fn runtime_panic_error(payload: &(dyn std::any::Any + Send)) -> CoreError {
    CoreError::Network {
        detail: format!(
            "the Tokio runtime panicked while running a call: {}",
            panic_payload_text(payload)
        ),
        source: None,
    }
}

fn shared_runtime() -> Result<Arc<tokio::runtime::Runtime>, CoreError> {
    let pid = std::process::id();
    let mut slot = PROCESS_RUNTIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((built_pid, runtime)) = slot.as_ref() {
        if *built_pid == pid {
            return Ok(Arc::clone(runtime));
        }
    }
    // The build is fallible twice over (Round 23): Builder::build
    // reports an error when the operating system refuses part of the
    // setup, and the worker launch inside the build can panic on a
    // thread refusal, which the red team produced live. Both shapes
    // land in the typed hierarchy here, where the build used to rest
    // on an expect whose panic crossed the PyO3 boundary as a
    // PanicException outside the hierarchy.
    let runtime = match std::panic::catch_unwind(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
    }) {
        Ok(Ok(runtime)) => Arc::new(runtime),
        Ok(Err(e)) => {
            return Err(CoreError::Network {
                detail: format!("could not build the Tokio runtime: {e}"),
                source: Some(Box::new(e)),
            });
        }
        Err(payload) => {
            return Err(CoreError::Network {
                detail: format!(
                    "could not build the Tokio runtime: {}",
                    panic_payload_text(&*payload)
                ),
                source: None,
            });
        }
    };
    if let Some((_, dead)) = slot.replace((pid, Arc::clone(&runtime))) {
        // The replaced runtime belongs to the parent process of a
        // fork. Its threads do not exist in this process, so it is
        // leaked on purpose. Dropping it would run shutdown against
        // that dead state for no benefit.
        std::mem::forget(dead);
    }
    Ok(runtime)
}

/// Run a core future on the shared runtime for a sync method,
/// keeping every failure inside the typed error hierarchy
/// (Round 23). A build failure returns from [`shared_runtime`] as a
/// typed error, and a panic raised while the runtime drives the
/// future is caught and returned as a network class error naming
/// the panic payload, where it used to cross the PyO3 boundary as a
/// PanicException.
fn block_on_guarded<F, T>(fut: F) -> Result<T, CoreError>
where
    F: Future<Output = Result<T, CoreError>>,
{
    let runtime = shared_runtime()?;
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(fut))) {
        Ok(result) => result,
        Err(payload) => Err(runtime_panic_error(&*payload)),
    }
}

/// Run a core future for an async method under a panic guard
/// (Round 23). A panic raised while the future is polled is caught
/// and returned as a network class error naming the panic payload,
/// matching the sync side's [`block_on_guarded`], where it used to
/// fail the spawned task and surface outside the typed hierarchy.
async fn run_guarded<F, T>(fut: F) -> Result<T, CoreError>
where
    F: Future<Output = Result<T, CoreError>>,
{
    match std::panic::AssertUnwindSafe(fut).catch_unwind().await {
        Ok(result) => result,
        Err(payload) => Err(runtime_panic_error(&*payload)),
    }
}

/// The stored output of one async call. The typed response is
/// serialized on the runtime worker that ran the call, which is
/// pure Rust work, and converted into Python objects later on the
/// thread that collects the result. Photo responses carry no
/// serialization step and move as they are.
type JsonStoredMetaTuple = (serde_json::Value, String, u16, Option<String>, f64);
type PhotoWithMetaTuple = (PhotoMedia, Option<String>, u16, Option<String>, f64);

enum CallOutput {
    Json(Result<(serde_json::Value, String, u16), CoreError>),
    JsonWithMeta(Result<JsonStoredMetaTuple, CoreError>),
    Photo(Result<(PhotoMedia, Option<String>, u16), CoreError>),
    PhotoWithMeta(Result<PhotoWithMetaTuple, CoreError>),
    /// The call was aborted before it completed (A50-013). The
    /// settle that stores this output claims the slot ahead of
    /// the completion write, so a handle collected after an abort
    /// reports the abort instead of answering that the result is
    /// not ready.
    Aborted,
}

/// The error an aborted call raises when its handle is collected
/// (A50-013). The abort ends the call on the transport side with
/// no HTTP response behind it, so it takes the network class,
/// and its detail names the abort.
fn aborted_error() -> CoreError {
    CoreError::Network {
        detail: "the call was aborted before it completed".to_string(),
        source: None,
    }
}

/// Serialize a JSON call result for storage in a call handle. A
/// value that fails to serialize fails the call with the same
/// decode error the sync path raises for it in [`result_to_py`].
///
/// The conversion runs under the same panic guard discipline as
/// the core future (Round 33, Info 9). It executes inside the
/// spawned task after [`run_guarded`] returns, so a panic there
/// would unwind the task before [`start_call`] writes the slot
/// or sets the done flag, and the Python pump would poll the
/// handle until the caller cancelled. A panic now settles the
/// call with the same network class error a guarded core panic
/// produces, so the slot is always written and the handle
/// always completes.
fn stored_json_with_meta<T>(
    result: Result<(T, String, u16, placekit_core::RequestMeta), CoreError>,
) -> CallOutput
where
    T: serde::Serialize,
{
    let stored = result.and_then(|(value, body, status, meta)| {
        to_value_guarded(&value)
            .map(|json| (json, body, status, meta.request_id, meta.latency_ms))
            .map_err(|e| attach_status(e, status))
    });
    CallOutput::JsonWithMeta(stored)
}

fn stored_json<T>(result: Result<(T, String, u16), CoreError>) -> CallOutput
where
    T: serde::Serialize,
{
    // The conversion routes through the one guarded helper
    // (audit A50-092). This seat carried its own inline copy of
    // the same catch and conversion before the fold.
    let stored = result.and_then(|(value, body, status)| {
        to_value_guarded(&value)
            .map(|json| (json, body, status))
            .map_err(|e| attach_status(e, status))
    });
    CallOutput::Json(stored)
}

/// The completion slot one async call writes exactly once, on the
/// runtime worker that ran the call. It holds only Rust state, so
/// writing it and later dropping it are safe on any thread at any
/// point in the life of the process, including interpreter exit.
struct CallSlot {
    output: Mutex<Option<CallOutput>>,
    done: AtomicBool,
    /// The write-once claim shared by the completion write and
    /// the abort path (A50-013). Exactly one settle wins, and the
    /// loser drops its output, so a call that already finished
    /// keeps its real output when its handle is aborted or
    /// dropped afterwards.
    settled: AtomicBool,
}

impl CallSlot {
    /// Claim the slot and store `output` as the call's result,
    /// returning whether this settle won the claim. The done flag
    /// is set only by the winning settle, after the output is
    /// stored, so a poller that sees done always finds the output
    /// in place.
    fn settle(&self, output: CallOutput) -> bool {
        if self
            .settled
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false;
        }
        match self.output.lock() {
            Ok(mut guard) => *guard = Some(output),
            Err(poisoned) => *poisoned.into_inner() = Some(output),
        }
        self.done.store(true, Ordering::SeqCst);
        true
    }
}

/// The handle an async method returns for one in flight call
/// (Round 30). The Python layer polls `is_done` from its event loop
/// thread and collects a finished call with `take_result`, so every
/// Python object for the call is built and destroyed on Python
/// threads. Dropping the handle aborts the call, which mirrors the
/// cancellation a dropped in flight call used to get and keeps a
/// forgotten handle from holding its request past the loop that
/// owned it.
#[pyclass(name = "CallHandle")]
struct PyCallHandle {
    slot: Arc<CallSlot>,
    join: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for PyCallHandle {
    fn drop(&mut self) {
        self.abort_call();
    }
}

impl PyCallHandle {
    /// Settle the handle as aborted, then abort the join. The
    /// settle comes first, so a completion racing the abort
    /// either claimed the slot already and keeps its output, or
    /// loses the claim and drops its output when it lands.
    fn abort_call(&self) {
        self.slot.settle(CallOutput::Aborted);
        self.abort_join();
    }

    fn abort_join(&self) {
        let taken = match self.join.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(join) = taken {
            join.abort();
        }
    }
}

#[pymethods]
impl PyCallHandle {
    /// Whether the call has finished and its output is stored.
    fn is_done(&self) -> bool {
        self.slot.done.load(Ordering::SeqCst)
    }

    /// Collect the stored output of a finished call, converting it
    /// to Python objects on this thread. Runs exactly once per
    /// finished call from the Python layer. A call with no stored
    /// output fails with a decode class error rather than a panic.
    fn take_result(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let output = match self.slot.output.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        match output {
            Some(CallOutput::Json(Ok((json, body, status)))) => {
                json_tuple_to_py(py, &json, body, status)
            }
            Some(CallOutput::Json(Err(err))) => Err(to_pyerr(py, err)),
            Some(CallOutput::JsonWithMeta(Ok((json, body, status, request_id, latency_ms)))) => {
                let typed = value_to_py(py, &json, Some(status))?;
                result_meta_tuple(py, typed, body, status, request_id, latency_ms)
            }
            Some(CallOutput::JsonWithMeta(Err(err))) => Err(to_pyerr(py, err)),
            Some(CallOutput::Photo(result)) => photo_to_py(py, result),
            Some(CallOutput::PhotoWithMeta(result)) => photo_meta_to_py(py, result),
            Some(CallOutput::Aborted) => Err(to_pyerr(py, aborted_error())),
            None => Err(to_pyerr(
                py,
                CoreError::Decode {
                    detail: "call result is not ready or was already collected".to_string(),
                    status: None,
                    source: None,
                },
            )),
        }
    }

    /// Abort the call if it is still running, settling the handle
    /// so a later collection reports the abort. The stored output
    /// of a call that already finished is left in place.
    fn abort(&self) {
        self.abort_call();
    }
}

/// Spawn one async call onto the shared runtime and return its
/// handle. The runtime is resolved here on a fallible path first
/// (Round 23), so a build failure raises as a typed error from the
/// calling method rather than a panic inside spawn machinery that
/// cannot return one.
fn start_call<F>(py: Python<'_>, fut: F) -> PyResult<PyCallHandle>
where
    F: Future<Output = CallOutput> + Send + 'static,
{
    let runtime = shared_runtime().map_err(|err| to_pyerr(py, err))?;
    let slot = Arc::new(CallSlot {
        output: Mutex::new(None),
        done: AtomicBool::new(false),
        settled: AtomicBool::new(false),
    });
    let task_slot = Arc::clone(&slot);
    let join = runtime.spawn(async move {
        let output = fut.await;
        task_slot.settle(output);
    });
    Ok(PyCallHandle {
        slot,
        join: Mutex::new(Some(join)),
    })
}

/// Translate a core error into a `PlacesError` with structured attributes
/// the Python layer uses to pick a concrete exception subclass. API errors
/// also carry the envelope `error_code`, the bare server message, the
/// parsed `details`, and any field or quota violations extracted from
/// them (C6. The typed violation entries joined them in audit A50-027).
/// Record the first attribute attachment failure on an error being
/// translated (R4-15); later failures do not overwrite it.
fn record_failure(slot: &mut Option<String>, result: PyResult<()>) {
    if let Err(e) = result {
        if slot.is_none() {
            *slot = Some(e.to_string());
        }
    }
}

/// Attach the response status to a decode error that does not
/// already carry one (audit A50-224). Conversion seats that hold
/// the status of the response being converted call this before
/// the error crosses, so a conversion failure reports the status
/// it arrived with, like every sibling decode seat in the core.
/// An error that already carries a status, and every non-decode
/// error, passes unchanged.
fn attach_status(err: CoreError, status: u16) -> CoreError {
    match err {
        CoreError::Decode {
            detail,
            status: None,
            source,
        } => CoreError::Decode {
            detail,
            status: Some(status),
            source,
        },
        other => other,
    }
}

fn to_pyerr(py: Python<'_>, err: CoreError) -> PyErr {
    let pyerr = PyErr::new::<PlacesError, _>(err.to_string());
    let instance = pyerr.value(py);
    // Every attribute attachment is attempted and the first failure is
    // remembered (R4-15). On any failure the caller gets the one
    // defined fallback below, the plainest PlacesError carrying the
    // message and the attachment failure, instead of an exception
    // object whose attributes silently went missing one by one.
    let mut first_failure: Option<String> = None;
    record_failure(&mut first_failure, instance.setattr("kind", err.kind()));
    record_failure(
        &mut first_failure,
        instance.setattr("status_code", err.status_code()),
    );
    record_failure(
        &mut first_failure,
        instance.setattr("google_status", err.google_status()),
    );
    record_failure(
        &mut first_failure,
        instance.setattr("error_code", err.error_code()),
    );
    record_failure(
        &mut first_failure,
        instance.setattr("status_mismatch", err.status_mismatch()),
    );
    record_failure(
        &mut first_failure,
        instance.setattr("retryable", err.retryable()),
    );
    record_failure(
        &mut first_failure,
        instance.setattr("retry_after", err.retry_after()),
    );
    record_failure(
        &mut first_failure,
        instance.setattr("server_message", err.server_message()),
    );
    record_failure(
        &mut first_failure,
        instance.setattr("request_id", err.request_id()),
    );
    // The details surface (the parsed details and the field and
    // quota views extracted from them) converts as one surface,
    // and it is best effort diagnostic payload rather than
    // classification. A value inside it that this layer cannot
    // convert, an integer literal past the interpreter's exact
    // conversion limit is the proven shape (Round 41, Finding 3),
    // used to count as an attachment failure like any other, so
    // the fallback below demoted the whole error to the plainest
    // PlacesError and the caller lost the class, the Google
    // status, the error code and the retryable flag the core had
    // classified, for the sake of the payload. The surface now
    // degrades to empty instead and records no failure, so the
    // classification attributes attached above stand exactly as
    // classified while the details and both views read empty for
    // that call.
    let details_result = serde_json::to_value(err.details())
        .map_err(|e| e.to_string())
        .and_then(|details| value_to_py(py, &details, None).map_err(|e| e.to_string()));
    let field_violations_result =
        value_to_py(py, &serde_json::Value::Array(err.field_violations()), None)
            .map_err(|e| e.to_string());
    let quota_violations_result =
        value_to_py(py, &serde_json::Value::Array(err.quota_violations()), None)
            .map_err(|e| e.to_string());
    // The typed violation entries (audit A50-027) ride the same
    // best effort surface. They are built from the same details,
    // and they degrade to empty with it.
    let field_violation_entries_result = value_to_py(
        py,
        &serde_json::Value::Array(
            err.field_violation_entries()
                .iter()
                .map(|entry| {
                    serde_json::json!({
                        "field": entry.field,
                        "description": entry.description,
                    })
                })
                .collect(),
        ),
        None,
    )
    .map_err(|e| e.to_string());
    let quota_violation_entries_result = value_to_py(
        py,
        &serde_json::Value::Array(
            err.quota_violation_entries()
                .iter()
                .map(|entry| {
                    serde_json::json!({
                        "subject": entry.subject,
                        "description": entry.description,
                        "quota_id": entry.quota_id,
                        "quota_metric": entry.quota_metric,
                        "quota_value": entry.quota_value,
                    })
                })
                .collect(),
        ),
        None,
    )
    .map_err(|e| e.to_string());
    match (
        details_result,
        field_violations_result,
        quota_violations_result,
        field_violation_entries_result,
        quota_violation_entries_result,
    ) {
        (
            Ok(details),
            Ok(field_violations),
            Ok(quota_violations),
            Ok(field_violation_entries),
            Ok(quota_violation_entries),
        ) => {
            record_failure(&mut first_failure, instance.setattr("details", details));
            record_failure(
                &mut first_failure,
                instance.setattr("field_violations", field_violations),
            );
            record_failure(
                &mut first_failure,
                instance.setattr("quota_violations", quota_violations),
            );
            record_failure(
                &mut first_failure,
                instance.setattr("field_violation_entries", field_violation_entries),
            );
            record_failure(
                &mut first_failure,
                instance.setattr("quota_violation_entries", quota_violation_entries),
            );
        }
        _ => {
            let empty = || pyo3::types::PyList::empty(py).unbind().into_any();
            record_failure(&mut first_failure, instance.setattr("details", empty()));
            record_failure(
                &mut first_failure,
                instance.setattr("field_violations", empty()),
            );
            record_failure(
                &mut first_failure,
                instance.setattr("quota_violations", empty()),
            );
            record_failure(
                &mut first_failure,
                instance.setattr("field_violation_entries", empty()),
            );
            record_failure(
                &mut first_failure,
                instance.setattr("quota_violation_entries", empty()),
            );
        }
    }
    if let Some(failure) = first_failure {
        return PyErr::new::<PlacesError, _>(format!(
            "{err} (error attributes could not be attached: {failure})"
        ));
    }
    pyerr
}

fn mask_from(py: Python<'_>, fields: Option<Vec<String>>) -> PyResult<Option<FieldMask>> {
    match fields {
        None => Ok(None),
        Some(paths) => FieldMask::new(paths).map(Some).map_err(|e| to_pyerr(py, e)),
    }
}

/// One address component as the Python layer hands it over, a
/// `(long_text, short_text, types)` triple of plain values. The
/// Python `placekit.address` module validates and materialises
/// caller values through its own funnels first, so what arrives
/// here is already checked data and the conversion into the
/// core's [`ComponentData`] cannot fail on shape.
///
/// Texts cross as byte strings in the form the Python layer's
/// surrogatepass codec produces, so a text carrying a lone
/// surrogate reaches the core exactly and comes back exactly,
/// where a Rust `String` crossing could not encode it at all.
type PyComponent = (Option<Vec<u8>>, Option<Vec<u8>>, Vec<Option<Vec<u8>>>);

fn components_from(py_components: Vec<PyComponent>) -> Vec<ComponentData> {
    py_components
        .into_iter()
        .map(|(long_text, short_text, types)| ComponentData {
            long_text,
            short_text,
            types,
        })
        .collect()
}

/// A city resolution as a plain tuple for the Python layer to
/// wrap in its `CityResolution` dataclass, in field order. Text
/// fields cross as byte strings on the same terms as the
/// component texts, and the carrier and confidence names cross
/// as plain strings because the core mints them itself.
type PyCityResolution = (
    Option<Vec<u8>>,
    Option<String>,
    String,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
    Option<String>,
);

/// A postal code result as a plain tuple for the Python layer
/// to wrap in its `PostalCodeResult` dataclass, in field order.
/// The shape matches the city row's, but the third slot is the
/// postal status, not a confidence, so the two contracts carry
/// separate names (audit A50-091).
type PyPostalCodeResult = (
    Option<Vec<u8>>,
    Option<String>,
    String,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
    Option<String>,
);

/// A district resolution as a plain tuple for the Python layer
/// to wrap in its `DistrictResolution` dataclass, in field
/// order, on the same crossing terms as the city row.
type PyDistrictResolution = (Option<Vec<u8>>, Option<String>, String, Option<Vec<u8>>);

fn city_to_py(resolution: placekit_core::address::CityResolution) -> PyCityResolution {
    (
        resolution.value,
        resolution.carrier.map(str::to_owned),
        resolution.confidence.to_owned(),
        resolution.country_code,
        resolution.competing_value,
        resolution.competing_carrier.map(str::to_owned),
    )
}

/// The indices of every component whose types contain the name.
#[pyfunction]
fn address_matching_indices(components: Vec<PyComponent>, type_name: Vec<u8>) -> Vec<usize> {
    placekit_core::address::matching_indices(&components_from(components), &type_name)
}

/// The index of the component the first nonempty long text
/// among the matches for a type sits on, so the Python layer
/// can hand back the caller component's own text object.
#[pyfunction]
fn address_first_long_text_index(
    components: Vec<PyComponent>,
    type_name: Vec<u8>,
) -> Option<usize> {
    placekit_core::address::first_long_text_index(&components_from(components), &type_name)
}

/// Every city reading for one component set and country code.
///
/// The last two arguments carry the lazy read state the core
/// documents. `postal_locality_read` false says the field has
/// not been read yet, and the answer then comes back as
/// `(true, [])` when the chain reaches the postal carrier, so
/// the Python layer reads the field at exactly the point the
/// old implementation read it and calls again with the flag set
/// and the read value (or `None`) in hand.
#[pyfunction]
#[pyo3(signature = (components, postal_locality_read, country_code, postal_locality))]
fn address_city_resolutions(
    components: Vec<PyComponent>,
    postal_locality_read: bool,
    country_code: Option<Vec<u8>>,
    postal_locality: Option<Vec<u8>>,
) -> (bool, Vec<PyCityResolution>) {
    let postal = if postal_locality_read {
        placekit_core::address::PostalLocality::Read(postal_locality)
    } else {
        placekit_core::address::PostalLocality::Unread
    };
    match placekit_core::address::city_resolutions(
        &components_from(components),
        country_code.as_deref(),
        &postal,
    ) {
        placekit_core::address::CityResolutions::Done(done) => {
            (false, done.into_iter().map(city_to_py).collect())
        }
        placekit_core::address::CityResolutions::NeedsPostalLocality => (true, Vec::new()),
    }
}

/// The district reading for one component set and country code,
/// as a `(value, carrier, confidence, country_code)` tuple.
#[pyfunction]
#[pyo3(signature = (components, country_code))]
fn address_district_resolution(
    components: Vec<PyComponent>,
    country_code: Option<Vec<u8>>,
) -> PyDistrictResolution {
    let district = placekit_core::address::district_resolution(
        &components_from(components),
        country_code.as_deref(),
    );
    (
        district.value,
        district.carrier.map(str::to_owned),
        district.confidence.to_owned(),
        district.country_code,
    )
}

/// The postal code reading composed from the two carrier
/// values, as a `(value, carrier, status, country_code,
/// competing_value, competing_carrier)` tuple.
#[pyfunction]
#[pyo3(signature = (country_code, component_value, postal_value))]
fn address_postal_code_result(
    country_code: Option<Vec<u8>>,
    component_value: Option<Vec<u8>>,
    postal_value: Option<Vec<u8>>,
) -> PyPostalCodeResult {
    let result =
        placekit_core::address::postal_code_result(country_code, component_value, postal_value);
    (
        result.value,
        result.carrier.map(str::to_owned),
        result.status.to_owned(),
        result.country_code,
        result.competing_value,
        result.competing_carrier.map(str::to_owned),
    )
}

/// The component level presence flags for one component set, as
/// a `(has_street_number, has_route, has_premise, has_subpremise,
/// is_premise_level, spans_multiple_routes, has_no_street_level)`
/// tuple.
#[pyfunction]
fn address_component_flags(
    components: Vec<PyComponent>,
) -> (bool, bool, bool, bool, bool, bool, bool) {
    let flags = placekit_core::address::component_flags(&components_from(components));
    (
        flags.has_street_number,
        flags.has_route,
        flags.has_premise,
        flags.has_subpremise,
        flags.is_premise_level,
        flags.spans_multiple_routes,
        flags.has_no_street_level,
    )
}

/// Whether one field path matches the construction grammar of
/// the Python `FieldMask`. The path crosses as a byte string in
/// the surrogatepass form the Python layer produces, so a path
/// carrying a lone surrogate is judged exactly (Round 54).
#[pyfunction]
fn mask_valid_path(path: Vec<u8>) -> bool {
    placekit_core::mask::valid_path(&path)
}

/// The index of the first invalid field path in a run, or
/// `None` when every path is valid, so the Python layer can
/// refuse the same path the per path verdict refused while
/// crossing once for the run (audit A50-149).
#[pyfunction]
fn mask_first_invalid_path(paths: Vec<Vec<u8>>) -> Option<usize> {
    placekit_core::mask::first_invalid_path(&paths)
}

/// The indices of the first occurrence of each distinct path,
/// in first seen order, for the Python layer to pick its own
/// caller objects at (Round 54).
#[pyfunction]
fn mask_unique_indices(paths: Vec<Vec<u8>>) -> Vec<usize> {
    placekit_core::mask::unique_indices(&paths)
}

/// The deterministic order for the keyed members of a set of
/// field paths, as index positions into the materialised list
/// the Python layer holds (Round 54).
#[pyfunction]
fn mask_sorted_order(keys: Vec<(u8, Vec<u8>)>) -> Vec<usize> {
    placekit_core::mask::sorted_order(&keys)
}

/// Classify the Google Places API (New) billing SKU tier for a list of
/// field paths and an optional endpoint name.
#[pyfunction]
#[pyo3(signature = (paths, endpoint=None))]
fn mask_tier(paths: Vec<Vec<u8>>, endpoint: Option<&str>) -> PyResult<&'static str> {
    let ep = match endpoint {
        None => None,
        Some(name) => Some(placekit_core::EndpointKind::parse(name).ok_or_else(|| {
            PyValueError::new_err(format!("unknown endpoint for mask_tier: {name:?}"))
        })?),
    };
    let mut strings = Vec::with_capacity(paths.len());
    for raw in paths {
        let Ok(s) = std::str::from_utf8(&raw) else {
            return Ok(placekit_core::BillingTier::Unknown.as_str());
        };
        strings.push(s.to_owned());
    }
    Ok(placekit_core::mask::mask_tier_for_paths(&strings, ep).as_str())
}

/// Whether the trace of one payload walk stays within the depth
/// limit. The Python layer walks the payload itself, through the
/// caller container protocols, and sends one event per container
/// visit as a single integer packing a kind tag and a depth. Only
/// the verdict crosses, and the trace is capped at the first
/// visit past the limit, so no container past that visit was
/// touched (Round 55).
#[pyfunction]
fn models_payload_depth_within_limit(trace: Vec<u64>) -> bool {
    placekit_core::models::payload_depth_within_limit(&trace)
}

/// Body fields the typed requests declare as booleans, by wire name.
/// The generic converter below applies Python truthiness to these,
/// so the string "false" used to reach the API as true (R5-R2). The
/// conversion layer now accepts only a real bool (or None) for them,
/// which also covers dict-shaped parameters such as routing
/// parameters that the Python layer passes through. The walker
/// descends through dicts, lists and tuples up to a hard depth
/// bound (MAX_BODY_DEPTH); anything deeper, including the infinite
/// descent of a self-referential structure, is a config error
/// instead of a stack overflow in the host interpreter. The table's
/// source is the set of boolean fields on the core's typed request
/// structs in placekit-core's models module, which names this table
/// in return (audit A50-094). A boolean field added on either side
/// must be added on both.
const BOOL_BODY_FIELDS: &[&str] = &[
    "openNow",
    "strictTypeFiltering",
    "includeQueryPredictions",
    "includePureServiceAreaBusinesses",
    "includeFutureOpeningBusinesses",
    "avoidTolls",
    "avoidHighways",
    "avoidFerries",
];

/// The deepest body nesting the conversion layer walks. Real Places
/// bodies nest a handful of levels; the bound exists so a cyclic or
/// absurdly deep caller structure fails as a typed error. The
/// generic converter in body_to_request only runs after this walk
/// passes, so it never sees a cycle either. (The other recursion in
/// this file, value_to_py, walks serde_json values built from the
/// core's own typed results, which are acyclic by construction and
/// not caller shaped.)
const MAX_BODY_DEPTH: usize = 128;

fn check_body_bools(value: &Bound<'_, PyAny>, depth: usize) -> Result<(), String> {
    if depth > MAX_BODY_DEPTH {
        return Err(format!(
            "request body is nested deeper than {MAX_BODY_DEPTH} levels; \
             check for a self-referential structure"
        ));
    }
    if let Ok(map) = value.cast::<PyDict>() {
        for (key, item) in map.iter() {
            if let Ok(name) = key.extract::<&str>() {
                if BOOL_BODY_FIELDS.contains(&name)
                    && !item.is_none()
                    && !item.is_instance_of::<PyBool>()
                {
                    // Same dialect as the Python layer's
                    // _validate_bool: the field name and the
                    // offending value's repr.
                    let shown = item
                        .repr()
                        .map(|repr| repr.to_string())
                        .unwrap_or_else(|_| item.get_type().to_string());
                    return Err(format!("{name} must be a bool, got {shown}"));
                }
            }
            check_body_bools(&item, depth + 1)?;
        }
    } else if let Ok(list) = value.cast::<PyList>() {
        for item in list.iter() {
            check_body_bools(&item, depth + 1)?;
        }
    } else if let Ok(tuple) = value.cast::<PyTuple>() {
        for item in tuple.iter() {
            check_body_bools(&item, depth + 1)?;
        }
    }
    Ok(())
}

fn body_to_request<T>(body: &Bound<'_, PyDict>) -> PyResult<T>
where
    T: serde::de::DeserializeOwned,
{
    if let Err(detail) = check_body_bools(body.as_any(), 0) {
        return Err(to_pyerr(body.py(), CoreError::Config { detail }));
    }
    // A body that does not fit the typed request shape is a local call
    // error (for example a circle in a Text Search location restriction,
    // which is rectangle only), so it raises the config error like the
    // core's own local validations instead of escaping as a bare
    // PyValueError outside the exception hierarchy.
    pythonize::depythonize(body.as_any()).map_err(|e| {
        to_pyerr(
            body.py(),
            CoreError::Config {
                detail: e.to_string(),
            },
        )
    })
}

fn value_to_py(py: Python<'_>, value: &Value, status: Option<u16>) -> PyResult<Py<PyAny>> {
    // Converted by hand rather than through a generic converter
    // (R4-19): with arbitrary precision numbers, a serde_json Number
    // serializes through a private envelope shape that generic
    // converters hand back as a dict, so every numeric field broke.
    // Here an integer keeps its exact value at any size (Python ints
    // are arbitrary precision too) and a float stays a float. The
    // status is the response the value came from, where the caller
    // holds one; it rides to the one refusal inside the conversion
    // that builds a decode error, so that error carries the status
    // it arrived with (audit A50-224). Callers with no response in
    // hand pass None.
    match value {
        Value::Null => Ok(py.None()),
        Value::Bool(b) => Ok(b.into_pyobject(py)?.to_owned().unbind().into_any()),
        Value::Number(n) => number_to_py(py, n, status),
        Value::String(s) => Ok(s.as_str().into_pyobject(py)?.unbind().into_any()),
        Value::Array(items) => {
            let list = pyo3::types::PyList::empty(py);
            for item in items {
                list.append(value_to_py(py, item, status)?)?;
            }
            Ok(list.unbind().into_any())
        }
        Value::Object(map) => {
            let dict = PyDict::new(py);
            for (key, item) in map {
                dict.set_item(key, value_to_py(py, item, status)?)?;
            }
            Ok(dict.unbind().into_any())
        }
    }
}

fn number_to_py(
    py: Python<'_>,
    n: &serde_json::Number,
    status: Option<u16>,
) -> PyResult<Py<PyAny>> {
    if let Some(i) = n.as_i64() {
        return Ok(i.into_pyobject(py)?.unbind().into_any());
    }
    if let Some(u) = n.as_u64() {
        return Ok(u.into_pyobject(py)?.unbind().into_any());
    }
    // The marker test below needs the number's full decimal text,
    // and formatting it into a heap String for every float and
    // every beyond u64 integer paid an allocation per number
    // purely to answer a three character membership question.
    // Format into a stack buffer instead; a repr that overflows
    // the buffer takes the heap path verbatim, so the verdict is
    // never computed over a prefix (audit A50-145). A 64 byte
    // buffer covers every f64 shortest repr and every integer of
    // up to 63 digits, so the heap path fires only for big
    // integers, where the allocation is noise beside the exact
    // conversion itself.
    struct ReprBuf {
        bytes: [u8; 64],
        len: usize,
        overflow: bool,
    }
    impl std::fmt::Write for ReprBuf {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let src = s.as_bytes();
            let room = self.bytes.len() - self.len;
            let take = room.min(src.len());
            self.bytes[self.len..self.len + take].copy_from_slice(&src[..take]);
            self.len += take;
            if take < src.len() {
                self.overflow = true;
            }
            Ok(())
        }
    }
    let mut buf = ReprBuf {
        bytes: [0; 64],
        len: 0,
        overflow: false,
    };
    let heap;
    let text: &str = match <ReprBuf as std::fmt::Write>::write_fmt(&mut buf, format_args!("{n}")) {
        Ok(()) if !buf.overflow => {
            std::str::from_utf8(&buf.bytes[..buf.len]).expect("a number repr is ASCII")
        }
        _ => {
            heap = n.to_string();
            &heap
        }
    };
    if !text.contains(['.', 'e', 'E']) {
        // An integer beyond u64: Python's int parses the exact
        // decimal text, so no digit is lost on the way across. Past
        // the interpreter's string conversion limit (4300 digits by
        // default) that parse refuses with a ValueError, and the
        // refusal must not escape as a bare builtin outside the
        // exception hierarchy (red team R1): it is a decode failure
        // of this layer, like every other conversion failure here.
        let builtins = pyo3::types::PyModule::import(py, "builtins")?;
        return match builtins.getattr("int")?.call1((text,)) {
            Ok(value) => Ok(value.unbind()),
            Err(_) => Err(to_pyerr(
                py,
                CoreError::Decode {
                    detail: format!(
                        "an integer in the response carries {} digits, beyond the interpreter limit for exact conversion",
                        text.trim_start_matches('-').len()
                    ),
                    status,
                    source: None,
                },
            )),
        };
    }
    Ok(n.as_f64()
        .unwrap_or(f64::NAN)
        .into_pyobject(py)?
        .unbind()
        .into_any())
}

/// The number envelope's serde name. Under the arbitrary precision
/// build the workspace pins, every serde_json number serializes as a
/// one field struct under this name whose single field carries the
/// number's exact decimal text, so a direct serializer meets every
/// number, typed or extra map alike, at this one seat.
const NUMBER_ENVELOPE_NAME: &str = "$serde_json::private::Number";

/// A direct serialization failure: either the Python error the
/// conversion itself built, which propagates as itself, or a serde
/// side message, which the seat renders as a decode failure.
#[derive(Debug)]
enum DirectError {
    Python(PyErr),
    Message(String),
}

impl From<PyErr> for DirectError {
    fn from(err: PyErr) -> Self {
        DirectError::Python(err)
    }
}

/// The primitive arms of the direct serializer convert through
/// pyo3 conversions whose error is Infallible (a bool or an
/// integer always becomes a Python object), and the `?` in those
/// arms converts through here. The match is empty because the
/// error cannot occur.
impl From<std::convert::Infallible> for DirectError {
    fn from(err: std::convert::Infallible) -> Self {
        match err {}
    }
}

impl std::fmt::Display for DirectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DirectError::Python(err) => write!(f, "{err}"),
            DirectError::Message(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for DirectError {}

impl serde::ser::Error for DirectError {
    fn custom<T: std::fmt::Display>(msg: T) -> Self {
        DirectError::Message(msg.to_string())
    }
}

/// The decode error source for a direct serializer failure: the
/// message is all the failure carries, rendered into the same decode
/// shape the guarded conversion's failure takes.
#[derive(Debug)]
struct DirectSerializeError(String);

impl std::fmt::Display for DirectSerializeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for DirectSerializeError {}

/// Build the statusless decode failure a direct serialization
/// failure settles as, the same shape [`to_value_guarded`] builds
/// for the guarded conversion's failure.
fn direct_serialize_failure(message: String) -> CoreError {
    CoreError::Decode {
        detail: message.clone(),
        status: None,
        source: Some(Box::new(DirectSerializeError(message))),
    }
}

/// Build a Python dict from key and value pairs in the order given.
fn dict_from_entries(
    py: Python<'_>,
    entries: Vec<(String, Py<PyAny>)>,
) -> Result<Py<PyAny>, DirectError> {
    let dict = PyDict::new(py);
    for (key, value) in entries {
        dict.set_item(key, value)?;
    }
    Ok(dict.unbind().into_any())
}

/// Build one Python dict from buffered map entries in the byte
/// sorted order the DOM's map imposes at every level. A repeated
/// key keeps its sorted position and its last value, the verdict
/// insertion in sorted order applies. Every map shaped seat of
/// the direct serializer finishes through here, so the ordering
/// rule lives in one place.
fn sorted_dict(
    py: Python<'_>,
    mut entries: Vec<(String, Py<PyAny>)>,
) -> Result<Py<PyAny>, DirectError> {
    entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    dict_from_entries(py, entries)
}

/// Build a Python list from items in the order given.
fn list_from_items(py: Python<'_>, items: Vec<Py<PyAny>>) -> Result<Py<PyAny>, DirectError> {
    let list = PyList::empty(py);
    for item in items {
        list.append(item)?;
    }
    Ok(list.unbind().into_any())
}

/// Build a Python int of any size from its exact decimal text, the
/// conversion an out of range integer scalar takes, mirroring the
/// text arm of [`number_to_py`].
fn exact_int(py: Python<'_>, text: &str) -> Result<Py<PyAny>, DirectError> {
    let builtins = PyModule::import(py, "builtins")?;
    Ok(builtins.getattr("int")?.call1((text,))?.unbind())
}

/// The direct serializer: a serde serializer whose output is the
/// Python object itself, building the typed result's Python form
/// without materializing the whole result DOM the guarded
/// conversion walks. Every verdict mirrors the two steps it
/// replaces, [`serde_json::to_value`] and [`value_to_py`]: maps and
/// structs emit their keys in byte sorted order with a repeated key
/// keeping its sorted position and its last value, the flatten
/// placement the derives produce through the map serializer;
/// numbers cross through the number envelope at [`number_to_py`]
/// itself; floats that are not finite cross as None; and a failure
/// at any point aborts the whole conversion, exactly as a failure
/// in either replaced step does.
struct DirectSerializer<'py> {
    py: Python<'py>,
    status: Option<u16>,
}

impl<'py> serde::Serializer for DirectSerializer<'py> {
    type Ok = Py<PyAny>;
    type Error = DirectError;

    type SerializeSeq = DirectSeq<'py>;
    type SerializeTuple = DirectSeq<'py>;
    type SerializeTupleStruct = DirectSeq<'py>;
    type SerializeTupleVariant = DirectVariantSeq<'py>;
    type SerializeMap = DirectMap<'py>;
    type SerializeStruct = DirectStruct<'py>;
    type SerializeStructVariant = DirectVariantMap<'py>;

    fn serialize_bool(self, value: bool) -> Result<Self::Ok, Self::Error> {
        Ok(value.into_pyobject(self.py)?.to_owned().unbind().into_any())
    }

    fn serialize_i8(self, value: i8) -> Result<Self::Ok, Self::Error> {
        Ok((value as i64).into_pyobject(self.py)?.unbind().into_any())
    }

    fn serialize_i16(self, value: i16) -> Result<Self::Ok, Self::Error> {
        Ok((value as i64).into_pyobject(self.py)?.unbind().into_any())
    }

    fn serialize_i32(self, value: i32) -> Result<Self::Ok, Self::Error> {
        Ok((value as i64).into_pyobject(self.py)?.unbind().into_any())
    }

    fn serialize_i64(self, value: i64) -> Result<Self::Ok, Self::Error> {
        Ok(value.into_pyobject(self.py)?.unbind().into_any())
    }

    fn serialize_i128(self, value: i128) -> Result<Self::Ok, Self::Error> {
        exact_int(self.py, &value.to_string())
    }

    fn serialize_u8(self, value: u8) -> Result<Self::Ok, Self::Error> {
        Ok((value as u64).into_pyobject(self.py)?.unbind().into_any())
    }

    fn serialize_u16(self, value: u16) -> Result<Self::Ok, Self::Error> {
        Ok((value as u64).into_pyobject(self.py)?.unbind().into_any())
    }

    fn serialize_u32(self, value: u32) -> Result<Self::Ok, Self::Error> {
        Ok((value as u64).into_pyobject(self.py)?.unbind().into_any())
    }

    fn serialize_u64(self, value: u64) -> Result<Self::Ok, Self::Error> {
        Ok(value.into_pyobject(self.py)?.unbind().into_any())
    }

    fn serialize_u128(self, value: u128) -> Result<Self::Ok, Self::Error> {
        exact_int(self.py, &value.to_string())
    }

    fn serialize_f32(self, value: f32) -> Result<Self::Ok, Self::Error> {
        if value.is_finite() {
            Ok((value as f64).into_pyobject(self.py)?.unbind().into_any())
        } else {
            Ok(self.py.None())
        }
    }

    fn serialize_f64(self, value: f64) -> Result<Self::Ok, Self::Error> {
        if value.is_finite() {
            Ok(value.into_pyobject(self.py)?.unbind().into_any())
        } else {
            Ok(self.py.None())
        }
    }

    fn serialize_char(self, value: char) -> Result<Self::Ok, Self::Error> {
        Ok(value
            .to_string()
            .into_pyobject(self.py)?
            .unbind()
            .into_any())
    }

    fn serialize_str(self, value: &str) -> Result<Self::Ok, Self::Error> {
        Ok(value.into_pyobject(self.py)?.unbind().into_any())
    }

    fn serialize_bytes(self, value: &[u8]) -> Result<Self::Ok, Self::Error> {
        // Bytes serialize as a JSON array of numbers, the form the
        // guarded conversion crosses; no result type reaches this
        // seat, photo bytes cross as bytes objects elsewhere.
        let items = value
            .iter()
            .map(|byte| Ok((*byte as u64).into_pyobject(self.py)?.unbind().into_any()))
            .collect::<Result<Vec<Py<PyAny>>, DirectError>>()?;
        list_from_items(self.py, items)
    }

    fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
        Ok(self.py.None())
    }

    fn serialize_some<T: serde::Serialize + ?Sized>(
        self,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
        Ok(self.py.None())
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<Self::Ok, Self::Error> {
        Ok(self.py.None())
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        Ok(variant.into_pyobject(self.py)?.unbind().into_any())
    }

    fn serialize_newtype_struct<T: serde::Serialize + ?Sized>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: serde::Serialize + ?Sized>(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        let inner = value.serialize(DirectSerializer {
            py: self.py,
            status: self.status,
        })?;
        dict_from_entries(self.py, vec![(variant.to_string(), inner)])
    }

    fn serialize_seq(self, _len: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        Ok(DirectSeq {
            py: self.py,
            status: self.status,
            items: Vec::new(),
        })
    }

    fn serialize_tuple(self, _len: usize) -> Result<Self::SerializeTuple, Self::Error> {
        Ok(DirectSeq {
            py: self.py,
            status: self.status,
            items: Vec::new(),
        })
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        Ok(DirectSeq {
            py: self.py,
            status: self.status,
            items: Vec::new(),
        })
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        Ok(DirectVariantSeq {
            py: self.py,
            status: self.status,
            variant: variant.to_string(),
            items: Vec::new(),
        })
    }

    fn serialize_map(self, _len: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        Ok(DirectMap {
            py: self.py,
            status: self.status,
            entries: Vec::new(),
            pending_key: None,
        })
    }

    fn serialize_struct(
        self,
        name: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        if name == NUMBER_ENVELOPE_NAME {
            Ok(DirectStruct::Number(DirectNumber {
                py: self.py,
                status: self.status,
                text: None,
            }))
        } else {
            Ok(DirectStruct::Map(DirectMap {
                py: self.py,
                status: self.status,
                entries: Vec::new(),
                pending_key: None,
            }))
        }
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        Ok(DirectVariantMap {
            py: self.py,
            status: self.status,
            variant: variant.to_string(),
            entries: Vec::new(),
        })
    }

    fn is_human_readable(&self) -> bool {
        true
    }
}

/// A sequence under construction for [`DirectSerializer`]: elements
/// accumulate and cross as one Python list at the end.
struct DirectSeq<'py> {
    py: Python<'py>,
    status: Option<u16>,
    items: Vec<Py<PyAny>>,
}

impl DirectSeq<'_> {
    fn finish(self) -> Result<Py<PyAny>, DirectError> {
        list_from_items(self.py, self.items)
    }

    fn push<T: serde::Serialize + ?Sized>(&mut self, value: &T) -> Result<(), DirectError> {
        let item = value.serialize(DirectSerializer {
            py: self.py,
            status: self.status,
        })?;
        self.items.push(item);
        Ok(())
    }
}

impl serde::ser::SerializeSeq for DirectSeq<'_> {
    type Ok = Py<PyAny>;
    type Error = DirectError;

    fn serialize_element<T: serde::Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.push(value)
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.finish()
    }
}

impl serde::ser::SerializeTuple for DirectSeq<'_> {
    type Ok = Py<PyAny>;
    type Error = DirectError;

    fn serialize_element<T: serde::Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.push(value)
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.finish()
    }
}

impl serde::ser::SerializeTupleStruct for DirectSeq<'_> {
    type Ok = Py<PyAny>;
    type Error = DirectError;

    fn serialize_field<T: serde::Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.push(value)
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.finish()
    }
}

/// A tuple variant under construction: the elements cross as one
/// list under the variant's name, the single key dict form the
/// guarded conversion produces for a variant.
struct DirectVariantSeq<'py> {
    py: Python<'py>,
    status: Option<u16>,
    variant: String,
    items: Vec<Py<PyAny>>,
}

impl serde::ser::SerializeTupleVariant for DirectVariantSeq<'_> {
    type Ok = Py<PyAny>;
    type Error = DirectError;

    fn serialize_field<T: serde::Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        let item = value.serialize(DirectSerializer {
            py: self.py,
            status: self.status,
        })?;
        self.items.push(item);
        Ok(())
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        let list = list_from_items(self.py, self.items)?;
        dict_from_entries(self.py, vec![(self.variant, list)])
    }
}

/// A map or struct under construction for [`DirectSerializer`]:
/// entries accumulate in arrival order and cross at the end sorted
/// by key, reproducing the byte sorted order the DOM's map imposes
/// at every level; a repeated key keeps its sorted position and its
/// last value, as an insert into that map settles.
struct DirectMap<'py> {
    py: Python<'py>,
    status: Option<u16>,
    entries: Vec<(String, Py<PyAny>)>,
    pending_key: Option<String>,
}

impl DirectMap<'_> {
    fn finish(self) -> Result<Py<PyAny>, DirectError> {
        sorted_dict(self.py, self.entries)
    }

    fn field<T: serde::Serialize + ?Sized>(
        &mut self,
        key: &str,
        value: &T,
    ) -> Result<(), DirectError> {
        let converted = value.serialize(DirectSerializer {
            py: self.py,
            status: self.status,
        })?;
        self.entries.push((key.to_string(), converted));
        Ok(())
    }
}

impl serde::ser::SerializeMap for DirectMap<'_> {
    type Ok = Py<PyAny>;
    type Error = DirectError;

    fn serialize_key<T: serde::Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Self::Error> {
        self.pending_key = Some(key.serialize(DirectText)?);
        Ok(())
    }

    fn serialize_value<T: serde::Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        let key = self
            .pending_key
            .take()
            .ok_or_else(|| DirectError::Message("map value without a key".to_string()))?;
        self.field(&key, value)
    }

    fn serialize_entry<K: serde::Serialize + ?Sized, V: serde::Serialize + ?Sized>(
        &mut self,
        key: &K,
        value: &V,
    ) -> Result<(), Self::Error> {
        let key = key.serialize(DirectText)?;
        self.field(&key, value)
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.finish()
    }
}

impl serde::ser::SerializeStruct for DirectMap<'_> {
    type Ok = Py<PyAny>;
    type Error = DirectError;

    fn serialize_field<T: serde::Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.field(key, value)
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.finish()
    }
}

/// A struct under construction for [`DirectSerializer`]: either a
/// map in progress or the number envelope, whose single field's
/// exact decimal text the capture holds for [`number_to_py`].
enum DirectStruct<'py> {
    Map(DirectMap<'py>),
    Number(DirectNumber<'py>),
}

impl serde::ser::SerializeStruct for DirectStruct<'_> {
    type Ok = Py<PyAny>;
    type Error = DirectError;

    fn serialize_field<T: serde::Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        match self {
            DirectStruct::Map(map) => serde::ser::SerializeStruct::serialize_field(map, key, value),
            DirectStruct::Number(number) => number.field(value),
        }
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        match self {
            DirectStruct::Map(map) => serde::ser::SerializeStruct::end(map),
            DirectStruct::Number(number) => number.end(),
        }
    }
}

/// The number envelope under construction: the field's value
/// arrives carrying its exact decimal text, held until the end
/// rebuilds the number and crosses it through [`number_to_py`], so
/// every number verdict, the integer arms, the float fallback, the
/// digit limit refusal, is the pinned conversion's own.
struct DirectNumber<'py> {
    py: Python<'py>,
    status: Option<u16>,
    text: Option<String>,
}

impl DirectNumber<'_> {
    fn field<T: serde::Serialize + ?Sized>(&mut self, value: &T) -> Result<(), DirectError> {
        self.text = Some(value.serialize(DirectText)?);
        Ok(())
    }

    fn end(self) -> Result<Py<PyAny>, DirectError> {
        let text = self
            .text
            .ok_or_else(|| DirectError::Message("number envelope carried no text".to_string()))?;
        let number: serde_json::Number = text
            .parse()
            .map_err(|e| DirectError::Message(format!("invalid number in envelope: {e}")))?;
        Ok(number_to_py(self.py, &number, self.status)?)
    }
}

/// A struct variant under construction: the fields cross as one
/// sorted dict under the variant's name, the single key dict form
/// the guarded conversion produces for a variant.
struct DirectVariantMap<'py> {
    py: Python<'py>,
    status: Option<u16>,
    variant: String,
    entries: Vec<(String, Py<PyAny>)>,
}

impl serde::ser::SerializeStructVariant for DirectVariantMap<'_> {
    type Ok = Py<PyAny>;
    type Error = DirectError;

    fn serialize_field<T: serde::Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        let converted = value.serialize(DirectSerializer {
            py: self.py,
            status: self.status,
        })?;
        self.entries.push((key.to_string(), converted));
        Ok(())
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        let inner = sorted_dict(self.py, self.entries)?;
        dict_from_entries(self.py, vec![(self.variant, inner)])
    }
}

/// A serializer that captures a string: map keys and the number
/// envelope's text field cross through it. Every other seat is an
/// error, as a non string key is under the guarded conversion.
struct DirectText;

impl serde::Serializer for DirectText {
    type Ok = String;
    type Error = DirectError;

    type SerializeSeq = serde::ser::Impossible<String, DirectError>;
    type SerializeTuple = serde::ser::Impossible<String, DirectError>;
    type SerializeTupleStruct = serde::ser::Impossible<String, DirectError>;
    type SerializeTupleVariant = serde::ser::Impossible<String, DirectError>;
    type SerializeMap = serde::ser::Impossible<String, DirectError>;
    type SerializeStruct = serde::ser::Impossible<String, DirectError>;
    type SerializeStructVariant = serde::ser::Impossible<String, DirectError>;

    fn serialize_bool(self, _value: bool) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_i8(self, _value: i8) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_i16(self, _value: i16) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_i32(self, _value: i32) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_i64(self, _value: i64) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_u8(self, _value: u8) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_u16(self, _value: u16) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_u32(self, _value: u32) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_u64(self, _value: u64) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_f32(self, _value: f32) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_f64(self, _value: f64) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_char(self, value: char) -> Result<Self::Ok, Self::Error> {
        Ok(value.to_string())
    }

    fn serialize_str(self, value: &str) -> Result<Self::Ok, Self::Error> {
        Ok(value.to_string())
    }

    fn serialize_bytes(self, _value: &[u8]) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_some<T: serde::Serialize + ?Sized>(
        self,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        Ok(variant.to_string())
    }

    fn serialize_newtype_struct<T: serde::Serialize + ?Sized>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: serde::Serialize + ?Sized>(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_seq(self, _len: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_tuple(self, _len: usize) -> Result<Self::SerializeTuple, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_map(self, _len: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        Err(DirectError::Message("expected text".to_string()))
    }
}

/// How a guarded direct conversion settles: a core failure carries
/// the core error out whole, a Python failure carries the Python
/// error out as itself. The seats render each through their own
/// standing mappings.
enum DirectFailure {
    Core(CoreError),
    Python(PyErr),
}

/// Run a conversion closure under the panic guard, the same guard
/// [`to_value_guarded`] gives the guarded conversion: the closure's
/// settled result passes through whole, and a panic anywhere in the
/// walk comes back as its payload rather than unwinding across the
/// boundary, for the caller to settle as the runtime panic error.
fn guarded_catch<T, E>(
    run: impl FnOnce() -> Result<T, E>,
) -> Result<Result<T, E>, Box<dyn std::any::Any + Send>> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(settled) => Ok(settled),
        Err(payload) => Err(payload),
    }
}

/// Convert a typed result straight to its Python form through
/// [`DirectSerializer`], under the panic guard. A failure the
/// serializer reports as a message settles as the same statusless
/// decode failure the guarded conversion's serialization failure
/// takes; a failure the conversion built as a Python error (the
/// digit limit refusal is the seat) passes through as itself, to be
/// statused by the caller exactly as [`value_to_py`]'s failures
/// are.
fn direct_to_py_guarded<T: serde::Serialize>(
    py: Python<'_>,
    value: &T,
    status: Option<u16>,
) -> Result<Py<PyAny>, DirectFailure> {
    match guarded_catch(|| match value.serialize(DirectSerializer { py, status }) {
        Ok(converted) => Ok(converted),
        Err(DirectError::Python(err)) => Err(DirectFailure::Python(err)),
        Err(DirectError::Message(message)) => {
            Err(DirectFailure::Core(direct_serialize_failure(message)))
        }
    }) {
        Ok(settled) => settled,
        Err(payload) => Err(DirectFailure::Core(runtime_panic_error(&*payload))),
    }
}

/// The guarded conversion's settled outcome for one typed value,
/// in the direct conversion's failure shapes. A seat whose direct
/// conversion refuses falls back to this, so the refusal the
/// caller sees is the guarded walk's. The two walks visit values
/// in different orders, the direct serializer in struct order and
/// the guarded walk in the DOM's byte sorted order, and when more
/// than one value in a result would refuse, the standing
/// behaviour is the refusal the sorted walk reaches first: the
/// digit limit refusal names its integer's digit count, so the
/// two orders can name different integers. Successful direct
/// conversions never reach here.
fn dom_to_py_settled<T: serde::Serialize>(
    py: Python<'_>,
    value: &T,
    status: Option<u16>,
) -> Result<Py<PyAny>, DirectFailure> {
    match to_value_guarded(value) {
        Ok(json) => value_to_py(py, &json, status).map_err(DirectFailure::Python),
        Err(e) => Err(DirectFailure::Core(e)),
    }
}

/// Convert one stored JSON call output into the Python result
/// tuple. Call handle collection is the caller: the stored form
/// is the async path's alone, and the sync path builds its tuple
/// through [`result_to_py`] instead.
fn json_tuple_to_py(
    py: Python<'_>,
    json: &Value,
    body: String,
    status: u16,
) -> PyResult<Py<PyAny>> {
    let typed = value_to_py(py, json, Some(status))?;
    result_tuple(py, typed, body, status)
}

/// Build the Python result tuple from the converted typed form,
/// the response body text and the HTTP status. Shared by every
/// seat that crosses a converted result, so all of them build the
/// identical tuple.
fn result_tuple(
    py: Python<'_>,
    typed: Py<PyAny>,
    body: String,
    status: u16,
) -> PyResult<Py<PyAny>> {
    let body = body.into_pyobject(py)?.unbind().into_any();
    let status = status.into_pyobject(py)?.unbind().into_any();
    let tuple = PyTuple::new(py, [typed, body, status])?;
    Ok(tuple.unbind().into_any())
}

fn result_meta_tuple(
    py: Python<'_>,
    typed: Py<PyAny>,
    body: String,
    status: u16,
    request_id: Option<String>,
    latency_ms: f64,
) -> PyResult<Py<PyAny>> {
    let body = body.into_pyobject(py)?.unbind().into_any();
    let status = status.into_pyobject(py)?.unbind().into_any();
    let req_id = request_id.into_pyobject(py)?.unbind().into_any();
    let latency = latency_ms.into_pyobject(py)?.unbind().into_any();
    let tuple = PyTuple::new(py, [typed, body, status, req_id, latency])?;
    Ok(tuple.unbind().into_any())
}

fn result_with_meta_to_py<T>(
    py: Python<'_>,
    result: Result<(T, String, u16, placekit_core::RequestMeta), CoreError>,
) -> PyResult<Py<PyAny>>
where
    T: serde::Serialize,
{
    match result {
        Ok((value, body, status, meta)) => {
            let typed = match direct_to_py_guarded(py, &value, Some(status))
                .or_else(|_| dom_to_py_settled(py, &value, Some(status)))
            {
                Ok(typed) => typed,
                Err(DirectFailure::Core(e)) => {
                    return Err(to_pyerr(py, attach_status(e, status)));
                }
                Err(DirectFailure::Python(e)) => return Err(e),
            };
            result_meta_tuple(py, typed, body, status, meta.request_id, meta.latency_ms)
        }
        Err(e) => Err(to_pyerr(py, e)),
    }
}

fn photo_meta_to_py(
    py: Python<'_>,
    result: Result<PhotoWithMetaTuple, CoreError>,
) -> PyResult<Py<PyAny>> {
    match result {
        Ok((media, body, status, request_id, latency_ms)) => {
            let base = photo_to_py(py, Ok((media, body, status)))?;
            let bound = base.bind(py).cast::<PyTuple>()?;
            let tag = bound.get_item(0)?.unbind();
            let first = bound.get_item(1)?.unbind();
            let second = bound.get_item(2)?.unbind();
            let status_py = bound.get_item(3)?.unbind();
            let req_id = request_id
                .into_pyobject(py)
                .map_err(|e| photo_conversion_err(py, e, status))?
                .unbind()
                .into_any();
            let latency = latency_ms
                .into_pyobject(py)
                .map_err(|e| photo_conversion_err(py, e, status))?
                .unbind()
                .into_any();
            let tuple = PyTuple::new(py, [tag, first, second, status_py, req_id, latency])
                .map_err(|e| photo_conversion_err(py, e, status))?;
            Ok(tuple.unbind().into_any())
        }
        Err(e) => Err(to_pyerr(py, e)),
    }
}

/// Serialize one typed result value under the panic guard
/// discipline the async path's stored form conversion already
/// runs (A50-012). A serialization failure returns the same
/// decode error the sync path has always raised for it. A panic
/// settles as the runtime panic error, the same error the async
/// path produces, instead of crossing the boundary unguarded.
fn to_value_guarded<T>(value: &T) -> Result<Value, CoreError>
where
    T: serde::Serialize,
{
    match guarded_catch(|| serde_json::to_value(value)) {
        Ok(Ok(json)) => Ok(json),
        Ok(Err(e)) => Err(CoreError::Decode {
            detail: e.to_string(),
            status: None,
            source: Some(Box::new(e)),
        }),
        Err(payload) => Err(runtime_panic_error(&*payload)),
    }
}

/// A JSON result crosses the boundary as a 3-tuple of the typed
/// dict, the response body text and the HTTP status (Round 16).
/// Attributes decode from the typed dict, exactly as they did when
/// the dict was the only payload. The Python layer parses the body
/// once and builds raw at every model level from it, which is what
/// makes raw the wire payload verbatim through the client. The
/// status rides along so a Python side conversion failure can
/// carry the status of the response it failed on.
fn result_to_py<T>(
    py: Python<'_>,
    result: Result<(T, String, u16), CoreError>,
) -> PyResult<Py<PyAny>>
where
    T: serde::Serialize,
{
    match result {
        Ok((value, body, status)) => {
            let typed = match direct_to_py_guarded(py, &value, Some(status))
                .or_else(|_| dom_to_py_settled(py, &value, Some(status)))
            {
                Ok(typed) => typed,
                Err(DirectFailure::Core(e)) => {
                    return Err(to_pyerr(py, attach_status(e, status)));
                }
                // A failure the conversion built as a Python error
                // carries its status from the conversion itself and
                // propagates as itself, exactly as it did through
                // the guarded path.
                Err(DirectFailure::Python(e)) => return Err(e),
            };
            result_tuple(py, typed, body, status)
        }
        Err(e) => Err(to_pyerr(py, e)),
    }
}

/// Photo results cross the boundary as a tagged 4-tuple so the Python
/// layer can tell the two wire forms apart: `("bytes", content, content
/// type, status)` for the downloaded image, `("uri", typed, body,
/// status)` when the redirect was skipped and the endpoint answered
/// with JSON, where typed is the typed form as a dict (the attribute
/// source) and body is the response body text (the raw source), the
/// same split the JSON endpoints cross with. The status rides as the
/// fourth element of both arms so a Python side conversion failure
/// can carry it.
/// A photo result conversion failure is a decode failure of this
/// layer (R4-22), reported inside the exception hierarchy like every
/// other conversion failure here, never as a bare PyValueError. The
/// error carries the status of the response being converted, which
/// both arms hold (audit A50-224).
fn photo_conversion_err(py: Python<'_>, e: impl std::fmt::Display, status: u16) -> PyErr {
    to_pyerr(
        py,
        CoreError::Decode {
            detail: e.to_string(),
            status: Some(status),
            source: None,
        },
    )
}

fn photo_to_py(
    py: Python<'_>,
    result: Result<(placekit_core::models::PhotoMedia, Option<String>, u16), CoreError>,
) -> PyResult<Py<PyAny>> {
    match result {
        Ok((placekit_core::models::PhotoMedia::Bytes(photo), _, status)) => {
            let tag = "bytes"
                .into_pyobject(py)
                .map_err(|e| photo_conversion_err(py, e, status))?
                .unbind()
                .into_any();
            let bytes = PyBytes::new(py, &photo.bytes).unbind().into_any();
            let content_type = photo
                .content_type
                .into_pyobject(py)
                .map_err(|e| photo_conversion_err(py, e, status))?
                .unbind()
                .into_any();
            let status_py = status
                .into_pyobject(py)
                .map_err(|e| photo_conversion_err(py, e, status))?
                .unbind()
                .into_any();
            let tuple = PyTuple::new(py, [tag, bytes, content_type, status_py])
                .map_err(|e| photo_conversion_err(py, e, status))?;
            Ok(tuple.unbind().into_any())
        }
        Ok((placekit_core::models::PhotoMedia::Uri(media), body, status)) => {
            let tag = "uri"
                .into_pyobject(py)
                .map_err(|e| photo_conversion_err(py, e, status))?
                .unbind()
                .into_any();
            // The typed dict crosses as the attribute source, like on
            // the JSON endpoints. PhotoMediaJson flattens what the
            // core does not type into its extra map, so the dict
            // carries the whole JSON form in typed shape. The body
            // text the core held beside the decode crosses with it as
            // the raw source. The core returns the body on this form
            // by construction. An absent body is a conversion failure
            // of this layer, never an empty raw.
            let typed = match direct_to_py_guarded(py, &media, Some(status))
                .or_else(|_| dom_to_py_settled(py, &media, Some(status)))
            {
                Ok(typed) => typed,
                Err(DirectFailure::Core(e)) => {
                    return Err(match e {
                        // The mapper renders its input into a fresh
                        // decode detail, so a decode error passes
                        // its bare detail rather than its rendered
                        // form, which already carries the decode
                        // prefix (audit A50-092, red team repair).
                        CoreError::Decode { detail, .. } => {
                            photo_conversion_err(py, detail, status)
                        }
                        other => photo_conversion_err(py, other, status),
                    });
                }
                Err(DirectFailure::Python(e)) => {
                    // A finished PlacesError out of the conversion
                    // (the giant integer refusal in number_to_py is
                    // the seat that builds one) propagates as
                    // itself, exactly as it does on the JSON
                    // endpoints; only raw conversion failures take
                    // the photo wrap R4-22 requires (audit A50-244).
                    return Err(if e.is_instance_of::<PlacesError>(py) {
                        e
                    } else {
                        photo_conversion_err(py, e, status)
                    });
                }
            };
            let body = body.ok_or_else(|| {
                photo_conversion_err(py, "photo URI result carried no response body", status)
            })?;
            let body = body
                .into_pyobject(py)
                .map_err(|e| photo_conversion_err(py, e, status))?
                .unbind()
                .into_any();
            let status_py = status
                .into_pyobject(py)
                .map_err(|e| photo_conversion_err(py, e, status))?
                .unbind()
                .into_any();
            let tuple = PyTuple::new(py, [tag, typed, body, status_py])
                .map_err(|e| photo_conversion_err(py, e, status))?;
            Ok(tuple.unbind().into_any())
        }
        Err(e) => Err(to_pyerr(py, e)),
    }
}

fn build_core_client(
    api_key: &str,
    base_url: Option<&str>,
    timeout: Option<f64>,
    max_response_bytes: Option<usize>,
    proxy: Option<&str>,
) -> Result<CoreClient, CoreError> {
    let mut builder = CoreClient::builder(api_key);
    if let Some(base_url) = base_url {
        builder = builder.base_url(base_url);
    }
    if let Some(timeout) = timeout {
        builder = builder.timeout(std::time::Duration::from_secs_f64(timeout));
    }
    if let Some(max_response_bytes) = max_response_bytes {
        builder = builder.max_response_bytes(max_response_bytes);
    }
    if let Some(proxy) = proxy {
        builder = builder.proxy(proxy);
    }
    builder.build()
}

fn validate_opt_timeout(timeout: Option<f64>) -> PyResult<Option<std::time::Duration>> {
    match timeout {
        None => Ok(None),
        Some(t) => {
            if !t.is_finite() || t <= 0.0 || t > MAX_TIMEOUT_SECONDS {
                return Err(PyValueError::new_err(
                    "timeout must be a positive, finite number of seconds, at most 3600",
                ));
            }
            Ok(Some(std::time::Duration::from_secs_f64(t)))
        }
    }
}

/// The one timeout cap every layer states, in seconds. The
/// Python wrapper names it `_MAX_TIMEOUT_SECONDS` and the
/// bindings name it here (audit A50-093), so the rule has one
/// spelling per layer instead of a bare literal at the check.
const MAX_TIMEOUT_SECONDS: f64 = 3600.0;

#[pyclass(name = "Client")]
struct PyClient {
    api_key: String,
    base_url: Option<String>,
    timeout: Option<f64>,
    max_response_bytes: Option<usize>,
    proxy: Option<String>,
    current: Mutex<(u32, Arc<CoreClient>)>,
}

impl PyClient {
    /// The core client for this process, rebuilt after a fork.
    fn handle(&self, py: Python<'_>) -> PyResult<Arc<CoreClient>> {
        let pid = std::process::id();
        let mut current = self
            .current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if current.0 == pid {
            return Ok(Arc::clone(&current.1));
        }
        let client = build_core_client(
            &self.api_key,
            self.base_url.as_deref(),
            self.timeout,
            self.max_response_bytes,
            self.proxy.as_deref(),
        )
        .map_err(|e| to_pyerr(py, e))?;
        let rebuilt = Arc::new(client);
        let (_, inherited) = std::mem::replace(&mut *current, (pid, Arc::clone(&rebuilt)));
        std::mem::forget(inherited);
        Ok(rebuilt)
    }
}

#[pymethods]
impl PyClient {
    #[new]
    #[pyo3(signature = (api_key, base_url=None, timeout=None, max_response_bytes=None, proxy=None))]
    fn new(
        py: Python<'_>,
        api_key: String,
        base_url: Option<String>,
        timeout: Option<f64>,
        max_response_bytes: Option<usize>,
        proxy: Option<String>,
    ) -> PyResult<Self> {
        let _ = validate_opt_timeout(timeout)?;
        let client = build_core_client(
            &api_key,
            base_url.as_deref(),
            timeout,
            max_response_bytes,
            proxy.as_deref(),
        )
        .map_err(|e| match e.kind() {
            "config" => PyValueError::new_err(e.to_string()),
            _ => to_pyerr(py, e),
        })?;
        Ok(Self {
            api_key,
            base_url,
            timeout,
            max_response_bytes,
            proxy,
            current: Mutex::new((std::process::id(), Arc::new(client))),
        })
    }

    // -- Text Search -------------------------------------------------------

    #[pyo3(signature = (body, fields=None))]
    fn text_search(
        &self,
        py: Python<'_>,
        body: Bound<'_, PyDict>,
        fields: Option<Vec<String>>,
    ) -> PyResult<Py<PyAny>> {
        let request: TextSearchRequest = body_to_request(&body)?;
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        let result = py.detach(|| {
            block_on_guarded(async move { inner.text_search(&request, mask.as_ref()).await })
        });
        result_to_py(py, result)
    }

    #[pyo3(signature = (body, fields=None))]
    fn text_search_async(
        &self,
        py: Python<'_>,
        body: Bound<'_, PyDict>,
        fields: Option<Vec<String>>,
    ) -> PyResult<PyCallHandle> {
        let request: TextSearchRequest = body_to_request(&body)?;
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        start_call(py, async move {
            let result = run_guarded(inner.text_search(&request, mask.as_ref())).await;
            stored_json(result)
        })
    }

    // -- Nearby Search -----------------------------------------------------

    #[pyo3(signature = (body, fields=None))]
    fn nearby_search(
        &self,
        py: Python<'_>,
        body: Bound<'_, PyDict>,
        fields: Option<Vec<String>>,
    ) -> PyResult<Py<PyAny>> {
        let request: NearbySearchRequest = body_to_request(&body)?;
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        let result = py.detach(|| {
            block_on_guarded(async move { inner.nearby_search(&request, mask.as_ref()).await })
        });
        result_to_py(py, result)
    }

    #[pyo3(signature = (body, fields=None))]
    fn nearby_search_async(
        &self,
        py: Python<'_>,
        body: Bound<'_, PyDict>,
        fields: Option<Vec<String>>,
    ) -> PyResult<PyCallHandle> {
        let request: NearbySearchRequest = body_to_request(&body)?;
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        start_call(py, async move {
            let result = run_guarded(inner.nearby_search(&request, mask.as_ref())).await;
            stored_json(result)
        })
    }

    // -- Place Details -----------------------------------------------------

    #[pyo3(signature = (place_id, fields=None, language_code=None, region_code=None, session_token=None))]
    fn place_details(
        &self,
        py: Python<'_>,
        place_id: String,
        fields: Option<Vec<String>>,
        language_code: Option<String>,
        region_code: Option<String>,
        session_token: Option<String>,
    ) -> PyResult<Py<PyAny>> {
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        let result = py.detach(|| {
            block_on_guarded(async move {
                inner
                    .place_details(
                        &place_id,
                        mask.as_ref(),
                        language_code.as_deref(),
                        region_code.as_deref(),
                        session_token.as_deref(),
                    )
                    .await
            })
        });
        result_to_py(py, result)
    }

    #[pyo3(signature = (place_id, fields=None, language_code=None, region_code=None, session_token=None))]
    fn place_details_async(
        &self,
        py: Python<'_>,
        place_id: String,
        fields: Option<Vec<String>>,
        language_code: Option<String>,
        region_code: Option<String>,
        session_token: Option<String>,
    ) -> PyResult<PyCallHandle> {
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        start_call(py, async move {
            let result = run_guarded(inner.place_details(
                &place_id,
                mask.as_ref(),
                language_code.as_deref(),
                region_code.as_deref(),
                session_token.as_deref(),
            ))
            .await;
            stored_json(result)
        })
    }

    // -- Autocomplete ------------------------------------------------------

    #[pyo3(signature = (body, fields=None))]
    fn autocomplete(
        &self,
        py: Python<'_>,
        body: Bound<'_, PyDict>,
        fields: Option<Vec<String>>,
    ) -> PyResult<Py<PyAny>> {
        let request: AutocompleteRequest = body_to_request(&body)?;
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        let result = py.detach(|| {
            block_on_guarded(async move { inner.autocomplete(&request, mask.as_ref()).await })
        });
        result_to_py(py, result)
    }

    #[pyo3(signature = (body, fields=None))]
    fn autocomplete_async(
        &self,
        py: Python<'_>,
        body: Bound<'_, PyDict>,
        fields: Option<Vec<String>>,
    ) -> PyResult<PyCallHandle> {
        let request: AutocompleteRequest = body_to_request(&body)?;
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        start_call(py, async move {
            let result = run_guarded(inner.autocomplete(&request, mask.as_ref())).await;
            stored_json(result)
        })
    }

    // -- Place Photos ------------------------------------------------------

    #[pyo3(signature = (photo_name, max_width_px=None, max_height_px=None, skip_http_redirect=false))]
    fn place_photo(
        &self,
        py: Python<'_>,
        photo_name: String,
        max_width_px: Option<u32>,
        max_height_px: Option<u32>,
        skip_http_redirect: bool,
    ) -> PyResult<Py<PyAny>> {
        let inner = self.handle(py)?;
        let result = py.detach(|| {
            block_on_guarded(async move {
                inner
                    .place_photo(&photo_name, max_width_px, max_height_px, skip_http_redirect)
                    .await
            })
        });
        photo_to_py(py, result)
    }

    #[pyo3(signature = (photo_name, max_width_px=None, max_height_px=None, skip_http_redirect=false))]
    fn place_photo_async(
        &self,
        py: Python<'_>,
        photo_name: String,
        max_width_px: Option<u32>,
        max_height_px: Option<u32>,
        skip_http_redirect: bool,
    ) -> PyResult<PyCallHandle> {
        let inner = self.handle(py)?;
        start_call(py, async move {
            let result = run_guarded(inner.place_photo(
                &photo_name,
                max_width_px,
                max_height_px,
                skip_http_redirect,
            ))
            .await;
            CallOutput::Photo(result)
        })
    }

    // -- With-meta & batch endpoints (v0.3.0) ------------------------------

    #[pyo3(signature = (body, fields=None, timeout=None))]
    fn text_search_with_meta(
        &self,
        py: Python<'_>,
        body: Bound<'_, PyDict>,
        fields: Option<Vec<String>>,
        timeout: Option<f64>,
    ) -> PyResult<Py<PyAny>> {
        let call_timeout = validate_opt_timeout(timeout)?;
        let request: TextSearchRequest = body_to_request(&body)?;
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        let result = py.detach(|| {
            block_on_guarded(async move {
                inner
                    .text_search_with_options(&request, mask.as_ref(), call_timeout)
                    .await
            })
        });
        result_with_meta_to_py(py, result)
    }

    #[pyo3(signature = (body, fields=None, timeout=None))]
    fn text_search_with_meta_async(
        &self,
        py: Python<'_>,
        body: Bound<'_, PyDict>,
        fields: Option<Vec<String>>,
        timeout: Option<f64>,
    ) -> PyResult<PyCallHandle> {
        let call_timeout = validate_opt_timeout(timeout)?;
        let request: TextSearchRequest = body_to_request(&body)?;
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        start_call(py, async move {
            let result =
                run_guarded(inner.text_search_with_options(&request, mask.as_ref(), call_timeout))
                    .await;
            stored_json_with_meta(result)
        })
    }

    #[pyo3(signature = (body, fields=None, timeout=None))]
    fn nearby_search_with_meta(
        &self,
        py: Python<'_>,
        body: Bound<'_, PyDict>,
        fields: Option<Vec<String>>,
        timeout: Option<f64>,
    ) -> PyResult<Py<PyAny>> {
        let call_timeout = validate_opt_timeout(timeout)?;
        let request: NearbySearchRequest = body_to_request(&body)?;
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        let result = py.detach(|| {
            block_on_guarded(async move {
                inner
                    .nearby_search_with_options(&request, mask.as_ref(), call_timeout)
                    .await
            })
        });
        result_with_meta_to_py(py, result)
    }

    #[pyo3(signature = (body, fields=None, timeout=None))]
    fn nearby_search_with_meta_async(
        &self,
        py: Python<'_>,
        body: Bound<'_, PyDict>,
        fields: Option<Vec<String>>,
        timeout: Option<f64>,
    ) -> PyResult<PyCallHandle> {
        let call_timeout = validate_opt_timeout(timeout)?;
        let request: NearbySearchRequest = body_to_request(&body)?;
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        start_call(py, async move {
            let result = run_guarded(inner.nearby_search_with_options(
                &request,
                mask.as_ref(),
                call_timeout,
            ))
            .await;
            stored_json_with_meta(result)
        })
    }

    #[pyo3(signature = (place_id, fields=None, language_code=None, region_code=None, session_token=None, timeout=None))]
    #[allow(clippy::too_many_arguments)]
    fn place_details_with_meta(
        &self,
        py: Python<'_>,
        place_id: String,
        fields: Option<Vec<String>>,
        language_code: Option<String>,
        region_code: Option<String>,
        session_token: Option<String>,
        timeout: Option<f64>,
    ) -> PyResult<Py<PyAny>> {
        let call_timeout = validate_opt_timeout(timeout)?;
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        let result = py.detach(|| {
            block_on_guarded(async move {
                inner
                    .place_details_with_options(
                        &place_id,
                        mask.as_ref(),
                        language_code.as_deref(),
                        region_code.as_deref(),
                        session_token.as_deref(),
                        call_timeout,
                    )
                    .await
            })
        });
        result_with_meta_to_py(py, result)
    }

    #[pyo3(signature = (place_id, fields=None, language_code=None, region_code=None, session_token=None, timeout=None))]
    #[allow(clippy::too_many_arguments)]
    fn place_details_with_meta_async(
        &self,
        py: Python<'_>,
        place_id: String,
        fields: Option<Vec<String>>,
        language_code: Option<String>,
        region_code: Option<String>,
        session_token: Option<String>,
        timeout: Option<f64>,
    ) -> PyResult<PyCallHandle> {
        let call_timeout = validate_opt_timeout(timeout)?;
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        start_call(py, async move {
            let result = run_guarded(inner.place_details_with_options(
                &place_id,
                mask.as_ref(),
                language_code.as_deref(),
                region_code.as_deref(),
                session_token.as_deref(),
                call_timeout,
            ))
            .await;
            stored_json_with_meta(result)
        })
    }

    #[pyo3(signature = (body, fields=None, timeout=None))]
    fn autocomplete_with_meta(
        &self,
        py: Python<'_>,
        body: Bound<'_, PyDict>,
        fields: Option<Vec<String>>,
        timeout: Option<f64>,
    ) -> PyResult<Py<PyAny>> {
        let call_timeout = validate_opt_timeout(timeout)?;
        let request: AutocompleteRequest = body_to_request(&body)?;
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        let result = py.detach(|| {
            block_on_guarded(async move {
                inner
                    .autocomplete_with_options(&request, mask.as_ref(), call_timeout)
                    .await
            })
        });
        result_with_meta_to_py(py, result)
    }

    #[pyo3(signature = (body, fields=None, timeout=None))]
    fn autocomplete_with_meta_async(
        &self,
        py: Python<'_>,
        body: Bound<'_, PyDict>,
        fields: Option<Vec<String>>,
        timeout: Option<f64>,
    ) -> PyResult<PyCallHandle> {
        let call_timeout = validate_opt_timeout(timeout)?;
        let request: AutocompleteRequest = body_to_request(&body)?;
        let mask = mask_from(py, fields)?;
        let inner = self.handle(py)?;
        start_call(py, async move {
            let result =
                run_guarded(inner.autocomplete_with_options(&request, mask.as_ref(), call_timeout))
                    .await;
            stored_json_with_meta(result)
        })
    }

    #[pyo3(signature = (photo_name, max_width_px=None, max_height_px=None, skip_http_redirect=false, timeout=None))]
    fn place_photo_with_meta(
        &self,
        py: Python<'_>,
        photo_name: String,
        max_width_px: Option<u32>,
        max_height_px: Option<u32>,
        skip_http_redirect: bool,
        timeout: Option<f64>,
    ) -> PyResult<Py<PyAny>> {
        let call_timeout = validate_opt_timeout(timeout)?;
        let inner = self.handle(py)?;
        let result = py.detach(|| {
            block_on_guarded(async move {
                inner
                    .place_photo_with_options(
                        &photo_name,
                        max_width_px,
                        max_height_px,
                        skip_http_redirect,
                        call_timeout,
                    )
                    .await
                    .map(|(media, body, status, meta)| {
                        (media, body, status, meta.request_id, meta.latency_ms)
                    })
            })
        });
        photo_meta_to_py(py, result)
    }

    #[pyo3(signature = (photo_name, max_width_px=None, max_height_px=None, skip_http_redirect=false, timeout=None))]
    fn place_photo_with_meta_async(
        &self,
        py: Python<'_>,
        photo_name: String,
        max_width_px: Option<u32>,
        max_height_px: Option<u32>,
        skip_http_redirect: bool,
        timeout: Option<f64>,
    ) -> PyResult<PyCallHandle> {
        let call_timeout = validate_opt_timeout(timeout)?;
        let inner = self.handle(py)?;
        start_call(py, async move {
            let result = run_guarded(inner.place_photo_with_options(
                &photo_name,
                max_width_px,
                max_height_px,
                skip_http_redirect,
                call_timeout,
            ))
            .await
            .map(|(media, body, status, meta)| {
                (media, body, status, meta.request_id, meta.latency_ms)
            });
            CallOutput::PhotoWithMeta(result)
        })
    }

    #[pyo3(signature = (items, max_concurrency=4, timeout=None))]
    fn place_photos_batch(
        &self,
        py: Python<'_>,
        items: Vec<(String, Option<u32>, Option<u32>)>,
        max_concurrency: usize,
        timeout: Option<f64>,
    ) -> PyResult<Vec<Py<PyAny>>> {
        if max_concurrency == 0 {
            return Err(PyValueError::new_err("max_concurrency must be at least 1"));
        }
        let call_timeout = validate_opt_timeout(timeout)?;
        let inner = self.handle(py)?;
        let count = items.len();
        let outcomes = py.detach(|| {
            block_on_guarded(async move {
                use futures_util::stream::StreamExt;
                let mut indexed: Vec<(usize, Result<PhotoWithMetaTuple, CoreError>)> =
                    futures_util::stream::iter(items.into_iter().enumerate())
                        .map(|(idx, (name, w, h))| {
                            let client = Arc::clone(&inner);
                            async move {
                                let res = client
                                    .place_photo_with_options(&name, w, h, false, call_timeout)
                                    .await
                                    .map(|(media, body, status, meta)| {
                                        (media, body, status, meta.request_id, meta.latency_ms)
                                    });
                                (idx, res)
                            }
                        })
                        .buffer_unordered(max_concurrency)
                        .collect()
                        .await;
                indexed.sort_by_key(|(idx, _)| *idx);
                Ok::<_, CoreError>(indexed)
            })
        });
        let indexed = outcomes.map_err(|e| to_pyerr(py, e))?;
        let mut out = Vec::with_capacity(count);
        for (_idx, res) in indexed {
            out.push(photo_meta_to_py(py, res)?);
        }
        Ok(out)
    }
}

#[pymodule]
fn _placekit(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyClient>()?;
    m.add_class::<PyCallHandle>()?;
    m.add("PlacesError", m.py().get_type::<PlacesError>())?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_function(wrap_pyfunction!(address_matching_indices, m)?)?;
    m.add_function(wrap_pyfunction!(address_first_long_text_index, m)?)?;
    m.add_function(wrap_pyfunction!(address_city_resolutions, m)?)?;
    m.add_function(wrap_pyfunction!(address_district_resolution, m)?)?;
    m.add_function(wrap_pyfunction!(address_postal_code_result, m)?)?;
    m.add_function(wrap_pyfunction!(address_component_flags, m)?)?;
    m.add_function(wrap_pyfunction!(mask_valid_path, m)?)?;
    m.add_function(wrap_pyfunction!(mask_first_invalid_path, m)?)?;
    m.add_function(wrap_pyfunction!(mask_unique_indices, m)?)?;
    m.add_function(wrap_pyfunction!(mask_sorted_order, m)?)?;
    m.add_function(wrap_pyfunction!(mask_tier, m)?)?;
    m.add_function(wrap_pyfunction!(models_payload_depth_within_limit, m)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A value whose serialization panics, standing in for the
    /// conversion panic Round 33 Info 9 records as not
    /// constructible through the shipped response types. Test
    /// only: no production code path builds one.
    struct PanickingValue;

    impl serde::Serialize for PanickingValue {
        fn serialize<S>(&self, _serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            panic!("synthetic serialization panic for the guard pin")
        }
    }

    /// A value whose serialization fails outright, for the
    /// A50-224 pins. Distinct from PanickingValue above, whose
    /// serialization panics and settles as the runtime panic
    /// error. Test only.
    struct FailingSerialize;

    impl serde::Serialize for FailingSerialize {
        fn serialize<S>(&self, _serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            Err(serde::ser::Error::custom("synthetic serialization failure"))
        }
    }

    /// The pin for the A50-224 helper. Only a statusless decode
    /// error gains the status; an error already carrying one
    /// keeps it, and every other error passes unchanged.
    /// The decode arms bind the detail as well as the status,
    /// and the filled arm binds the source, so a rebuild of the
    /// error that dropped either fails here (A50-230).
    #[test]
    fn attach_status_fills_only_a_statusless_decode_error() {
        let filled = attach_status(
            CoreError::Decode {
                detail: "boom".to_string(),
                status: None,
                source: Some(Box::new(std::io::Error::other("root cause"))),
            },
            200,
        );
        match filled {
            CoreError::Decode {
                detail,
                status,
                source,
            } => {
                assert_eq!(detail, "boom");
                assert_eq!(status, Some(200));
                let source = source.expect("the filled error keeps its source");
                assert_eq!(source.to_string(), "root cause");
            }
            _ => panic!("a decode error must stay a decode error"),
        }
        let kept = attach_status(
            CoreError::Decode {
                detail: "boom".to_string(),
                status: Some(404),
                source: None,
            },
            200,
        );
        match kept {
            CoreError::Decode { detail, status, .. } => {
                assert_eq!(detail, "boom");
                assert_eq!(status, Some(404));
            }
            _ => panic!("a decode error must stay a decode error"),
        }
        let untouched = attach_status(
            CoreError::Network {
                detail: "down".to_string(),
                source: None,
            },
            200,
        );
        match untouched {
            CoreError::Network { detail, .. } => assert_eq!(detail, "down"),
            _ => panic!("a network error must pass unchanged"),
        }
    }

    /// The pin for the A50-224 stored form seat. A serialization
    /// failure inside stored_json consumed a result tuple that
    /// carried the response status, and the stored error now
    /// carries that status instead of none.
    #[test]
    fn stored_json_attaches_the_status_to_a_serialization_failure() {
        match stored_json(Ok((FailingSerialize, "body".to_string(), 200))) {
            CallOutput::Json(Err(CoreError::Decode { detail, status, .. })) => {
                assert!(
                    detail.contains("synthetic serialization failure"),
                    "{detail}"
                );
                assert_eq!(status, Some(200));
            }
            _ => panic!("a serialization failure must store as a decode error carrying the status"),
        }
    }

    /// The pin for the Round 33 repair. A panic inside the
    /// stored form conversion settles the call as the network
    /// class runtime panic error instead of unwinding, so the
    /// completion slot is written and the handle completes.
    /// Against the unguarded conversion this test fails by the
    /// panic escaping `stored_json` itself.
    #[test]
    fn stored_json_settles_a_serialization_panic_as_the_runtime_panic_error() {
        let output = stored_json(Ok((PanickingValue, String::new(), 200)));
        match output {
            CallOutput::Json(Err(CoreError::Network { detail, .. })) => {
                assert!(
                    detail.contains("synthetic serialization panic for the guard pin"),
                    "{detail}"
                );
            }
            _ => panic!("a conversion panic must settle as the runtime panic error"),
        }
    }

    /// The ordinary shapes the guard leaves untouched: a value
    /// that serializes is stored with its body and status, and a
    /// core error passes through as itself.
    #[test]
    fn stored_json_keeps_the_ordinary_shapes() {
        let mut value = serde_json::Map::new();
        value.insert("id".to_string(), Value::from("places/test"));
        match stored_json(Ok((Value::Object(value), "body".to_string(), 200))) {
            CallOutput::Json(Ok((json, body, status))) => {
                assert_eq!(json["id"], Value::from("places/test"));
                assert_eq!(body, "body");
                assert_eq!(status, 200);
            }
            _ => panic!("a serializable value must be stored whole"),
        }
        let err = CoreError::Decode {
            detail: "boom".to_string(),
            status: None,
            source: None,
        };
        match stored_json::<Value>(Err(err)) {
            CallOutput::Json(Err(CoreError::Decode { detail, .. })) => {
                assert_eq!(detail, "boom");
            }
            _ => panic!("a core error must pass through as itself"),
        }
    }

    /// The pin for the A50-012 repair. The sync conversion runs
    /// under the same guard as the stored form conversion, so a
    /// panicking value settles as the runtime panic error here
    /// too. Against the unguarded conversion this test fails by
    /// the panic escaping `to_value_guarded` itself.
    #[test]
    fn to_value_guarded_settles_a_serialization_panic_as_the_runtime_panic_error() {
        match to_value_guarded(&PanickingValue) {
            Err(CoreError::Network { detail, .. }) => {
                assert!(
                    detail.contains("synthetic serialization panic for the guard pin"),
                    "{detail}"
                );
            }
            _ => panic!("a conversion panic must settle as the runtime panic error"),
        }
        // A plain value still serializes whole.
        let json = to_value_guarded(&Value::from("plain")).expect("a plain value serializes");
        assert_eq!(json, Value::from("plain"));
    }

    /// The direct serializer's number envelope rebuilds each number
    /// from the exact decimal text its serialization carries, which
    /// is the number's own rendering: the wire parser normalizes an
    /// exponent spelling on the way in, and the stored text is what
    /// crosses. The rebuild from that carried text must be the same
    /// number: same rendering, same integer arms, same float verdict
    /// bit for bit. A rebuild that reprinted the text, rounded it,
    /// or reclassified an integer as a float fails here on the
    /// battery member it changes.
    #[test]
    fn direct_number_reconstruction_keeps_the_number_verdicts() {
        let texts = [
            "0",
            "-0",
            "1",
            "-1",
            "255",
            "65535",
            "4294967295",
            "9007199254740993",
            "9223372036854775807",
            "-9223372036854775808",
            "9223372036854775808",
            "18446744073709551615",
            "18446744073709551616",
            "-9223372036854775809",
            "340282366920938463463374607431768211456",
            "123456789012345678901234567890123456789012345678901234567890",
            "0.5",
            "-0.0",
            "5e-324",
            "1.7976931348623157e308",
            "1e400",
            "-1e400",
            "1e-400",
            "4.123456789012345678901234567890",
            "3.141592653589793238462643383279",
        ];
        for text in texts {
            let wire: serde_json::Number =
                serde_json::from_str(text).expect("the battery text parses as a number");
            // The text the envelope carries is the number's own
            // rendering, the stored text the wire parse settled.
            let carried = wire.to_string();
            let rebuilt: serde_json::Number = carried
                .parse()
                .expect("the carried number rendering parses as a Number");
            assert_eq!(rebuilt, wire, "{text}");
            assert_eq!(rebuilt.to_string(), carried, "{text}");
            assert_eq!(rebuilt.as_i64(), wire.as_i64(), "{text}");
            assert_eq!(rebuilt.as_u64(), wire.as_u64(), "{text}");
            assert_eq!(
                rebuilt.as_f64().map(f64::to_bits),
                wire.as_f64().map(f64::to_bits),
                "{text}"
            );
        }
    }

    /// The direct conversion's own guard pin, the seat round 17's
    /// read requires: a panic inside a direct conversion closure
    /// comes back as its payload rather than unwinding across the
    /// boundary, the payload settles as the runtime panic error
    /// exactly as `direct_to_py_guarded` settles it, and the
    /// ordinary shapes pass through untouched. Against an unguarded
    /// closure this test fails by the panic escaping `guarded_catch`
    /// itself. The pin runs over core errors only, the shape every
    /// guard pin in this module takes.
    #[test]
    fn direct_guard_settles_a_panic_as_the_runtime_panic_error() {
        let settled: Result<Result<(), CoreError>, _> =
            guarded_catch(|| panic!("synthetic direct serializer panic for the guard pin"));
        match settled {
            Err(payload) => match runtime_panic_error(&*payload) {
                CoreError::Network { detail, .. } => {
                    assert!(
                        detail.contains("synthetic direct serializer panic for the guard pin"),
                        "{detail}"
                    );
                }
                _ => panic!("a panic payload must settle as the runtime panic error"),
            },
            _ => panic!("a conversion panic must come back as its payload"),
        }
        // A settled core failure passes through as itself.
        let failure: Result<Result<(), CoreError>, _> = guarded_catch(|| {
            Err(CoreError::Decode {
                detail: "boom".to_string(),
                status: None,
                source: None,
            })
        });
        match failure {
            Ok(Err(CoreError::Decode { detail, .. })) => {
                assert_eq!(detail, "boom");
            }
            _ => panic!("a core failure must pass through as itself"),
        }
        // A success passes through as itself.
        let ok: Result<Result<u32, CoreError>, _> = guarded_catch(|| Ok(7));
        assert!(matches!(ok, Ok(Ok(7))));
    }

    /// The pin for the A50-013 repair. The slot settles exactly
    /// once, whichever of the completion write and the abort
    /// claims it first, and the losing settle drops its output.
    #[test]
    fn call_slot_settles_exactly_once_for_abort_and_completion() {
        // Completion first: the abort settle loses and the real
        // output stands.
        let slot = CallSlot {
            output: Mutex::new(None),
            done: AtomicBool::new(false),
            settled: AtomicBool::new(false),
        };
        assert!(slot.settle(CallOutput::Json(Ok((Value::Null, String::new(), 200)))));
        assert!(!slot.settle(CallOutput::Aborted));
        assert!(slot.done.load(Ordering::SeqCst));
        let output = match slot.output.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        assert!(matches!(output, Some(CallOutput::Json(Ok((_, _, 200))))));
        // Abort first: the completion settle loses and the
        // aborted output stands.
        let slot = CallSlot {
            output: Mutex::new(None),
            done: AtomicBool::new(false),
            settled: AtomicBool::new(false),
        };
        assert!(slot.settle(CallOutput::Aborted));
        assert!(!slot.settle(CallOutput::Json(Ok((Value::Null, String::new(), 200)))));
        assert!(slot.done.load(Ordering::SeqCst));
        let output = match slot.output.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        assert!(matches!(output, Some(CallOutput::Aborted)));
    }

    /// One component in the plain form the bindings consume,
    /// built the way the core test module builds its component
    /// data, so the bindings tests below drive the same shapes
    /// the core tests do.
    fn py_comp(long: Option<&str>, short: Option<&str>, types: &[&str]) -> PyComponent {
        (
            long.map(|text| text.as_bytes().to_vec()),
            short.map(|text| text.as_bytes().to_vec()),
            types
                .iter()
                .map(|name| Some(name.as_bytes().to_vec()))
                .collect(),
        )
    }

    /// One row of the component flags battery below, a
    /// component set beside the seven slot readings it must
    /// produce, in the tuple order the flags doc states.
    type FlagsCase = (Vec<PyComponent>, (bool, bool, bool, bool, bool, bool, bool));

    /// The pin for the city row conversion the Round 63 audit
    /// named. Three of the six slots carry the same type, an
    /// optional byte string holding the value, the country code
    /// and the competing value, and two more carry an optional
    /// string, so a transposition inside either family compiles
    /// cleanly and only a test with a distinct sentinel in every
    /// field catches it. The full shape puts a different value
    /// in all six fields, the empty shape pins where every
    /// absence lands, and the asymmetric shape pins the string
    /// pair when only the competing side is populated.
    #[test]
    fn city_to_py_keeps_every_field_in_its_own_slot() {
        let full = placekit_core::address::CityResolution {
            value: Some(b"city-value".to_vec()),
            carrier: Some("carrier-main"),
            confidence: "confidence-grade",
            country_code: Some(b"CC".to_vec()),
            competing_value: Some(b"rival-value".to_vec()),
            competing_carrier: Some("carrier-rival"),
        };
        assert_eq!(
            city_to_py(full),
            (
                Some(b"city-value".to_vec()),
                Some("carrier-main".to_owned()),
                "confidence-grade".to_owned(),
                Some(b"CC".to_vec()),
                Some(b"rival-value".to_vec()),
                Some("carrier-rival".to_owned()),
            )
        );
        let empty = placekit_core::address::CityResolution {
            value: None,
            carrier: None,
            confidence: "none",
            country_code: None,
            competing_value: None,
            competing_carrier: None,
        };
        assert_eq!(
            city_to_py(empty),
            (None, None, "none".to_owned(), None, None, None)
        );
        let asymmetric = placekit_core::address::CityResolution {
            value: None,
            carrier: None,
            confidence: "contested",
            country_code: None,
            competing_value: Some(b"rival-value".to_vec()),
            competing_carrier: Some("carrier-rival"),
        };
        assert_eq!(
            city_to_py(asymmetric),
            (
                None,
                None,
                "contested".to_owned(),
                None,
                Some(b"rival-value".to_vec()),
                Some("carrier-rival".to_owned()),
            )
        );
    }

    /// The pin for the lazy read protocol the Round 63 audit
    /// named, and for the row shape that travels with it. An
    /// unread postal locality on a chain that reaches the postal
    /// carrier answers the needs flag with an empty row list,
    /// and the flag is the only thing separating that answer
    /// from a finished chain whose one row is the no city row,
    /// so both answers are pinned here. The contested British
    /// set pins the row conversion inside the done arm, two
    /// rows whose value and competing value trade places.
    #[test]
    fn address_city_resolutions_pins_the_lazy_protocol_and_row_order() {
        // Unread, on the generic chain with nothing read locally.
        let (needs, rows) = address_city_resolutions(Vec::new(), false, Some(b"US".to_vec()), None);
        assert!(needs);
        assert!(rows.is_empty());
        // Unread on the Emirates chain, which also falls to the
        // postal carrier when no locality component stands.
        let (needs, rows) = address_city_resolutions(Vec::new(), false, Some(b"AE".to_vec()), None);
        assert!(needs);
        assert!(rows.is_empty());
        // Read with a value in hand, the done arm carries the
        // postal reading in its one row, in field order.
        let (needs, rows) = address_city_resolutions(
            Vec::new(),
            true,
            Some(b"US".to_vec()),
            Some(b"PostalVille".to_vec()),
        );
        assert!(!needs);
        assert_eq!(
            rows,
            vec![(
                Some(b"PostalVille".to_vec()),
                Some("postal_address_locality".to_owned()),
                "heuristic".to_owned(),
                Some(b"US".to_vec()),
                None,
                None,
            )]
        );
        // Read with no value, the done arm carries the no city
        // row, which the flag alone separates from the unread
        // answer above.
        let (needs, rows) = address_city_resolutions(Vec::new(), true, Some(b"US".to_vec()), None);
        assert!(!needs);
        assert_eq!(
            rows,
            vec![(
                None,
                None,
                "none".to_owned(),
                Some(b"US".to_vec()),
                None,
                None
            )]
        );
        // The contested British set answers done at once, two
        // rows with the rival text in the competing slot of each.
        let components = vec![
            py_comp(Some("AlphaCity"), None, &["locality"]),
            py_comp(Some("BetaTown"), None, &["postal_town"]),
        ];
        let (needs, rows) = address_city_resolutions(components, false, Some(b"GB".to_vec()), None);
        assert!(!needs);
        assert_eq!(
            rows,
            vec![
                (
                    Some(b"AlphaCity".to_vec()),
                    Some("locality".to_owned()),
                    "contested".to_owned(),
                    Some(b"GB".to_vec()),
                    Some(b"BetaTown".to_vec()),
                    Some("postal_town".to_owned()),
                ),
                (
                    Some(b"BetaTown".to_vec()),
                    Some("postal_town".to_owned()),
                    "contested".to_owned(),
                    Some(b"GB".to_vec()),
                    Some(b"AlphaCity".to_vec()),
                    Some("locality".to_owned()),
                ),
            ]
        );
    }

    /// The pin for the district tuple the Round 63 audit named.
    /// The value and the country code are both optional byte
    /// strings, so the unrouted shape is the sharp one. It
    /// carries a district shaped component the reading must not
    /// take, and a transposition of the two byte slots would
    /// put the country bytes in the value slot of a row that
    /// should stand empty everywhere but the country slot.
    #[test]
    fn address_district_resolution_keeps_value_and_country_apart() {
        let japan = vec![py_comp(
            Some("DistrictValue"),
            None,
            &["sublocality_level_2"],
        )];
        assert_eq!(
            address_district_resolution(japan, Some(b"JP".to_vec())),
            (
                Some(b"DistrictValue".to_vec()),
                Some("sublocality_level_2".to_owned()),
                "primary".to_owned(),
                Some(b"JP".to_vec()),
            )
        );
        let emirates = vec![py_comp(
            Some("EmirateDistrict"),
            None,
            &["sublocality_level_1"],
        )];
        assert_eq!(
            address_district_resolution(emirates, Some(b"AE".to_vec())),
            (
                Some(b"EmirateDistrict".to_vec()),
                Some("sublocality_level_1".to_owned()),
                "primary".to_owned(),
                Some(b"AE".to_vec()),
            )
        );
        let unrouted = vec![py_comp(
            Some("DistrictValue"),
            None,
            &["sublocality_level_2"],
        )];
        assert_eq!(
            address_district_resolution(unrouted, Some(b"US".to_vec())),
            (None, None, "none".to_owned(), Some(b"US".to_vec()))
        );
        assert_eq!(
            address_district_resolution(Vec::new(), Some(b"JP".to_vec())),
            (None, None, "none".to_owned(), Some(b"JP".to_vec()))
        );
    }

    /// The pin for the postal code tuple the Round 63 audit
    /// named. The function returns the city row type with its
    /// status standing in the slot the city tuple uses for its
    /// confidence, so the status word is pinned in that slot on
    /// every shape, and the component and postal values are
    /// distinct sentinels no slot shares with another.
    #[test]
    fn address_postal_code_result_places_status_in_the_confidence_slot() {
        // Both carriers, different codes. The component value
        // headlines and the postal value competes.
        assert_eq!(
            address_postal_code_result(
                Some(b"CC".to_vec()),
                Some(b"COMP-111".to_vec()),
                Some(b"POST-222".to_vec()),
            ),
            (
                Some(b"COMP-111".to_vec()),
                Some("postal_code".to_owned()),
                "present".to_owned(),
                Some(b"CC".to_vec()),
                Some(b"POST-222".to_vec()),
                Some("postal_address_postal_code".to_owned()),
            )
        );
        // Both carriers, the same code. One value under the
        // combined carrier and no competing side.
        assert_eq!(
            address_postal_code_result(
                Some(b"CC".to_vec()),
                Some(b"SAME-9".to_vec()),
                Some(b"SAME-9".to_vec()),
            ),
            (
                Some(b"SAME-9".to_vec()),
                Some("both_postal_carriers".to_owned()),
                "present".to_owned(),
                Some(b"CC".to_vec()),
                None,
                None,
            )
        );
        // The component carrier alone.
        assert_eq!(
            address_postal_code_result(Some(b"CC".to_vec()), Some(b"COMP-111".to_vec()), None),
            (
                Some(b"COMP-111".to_vec()),
                Some("postal_code".to_owned()),
                "present".to_owned(),
                Some(b"CC".to_vec()),
                None,
                None,
            )
        );
        // The postal carrier alone. Its value headlines under
        // its own carrier name.
        assert_eq!(
            address_postal_code_result(Some(b"CC".to_vec()), None, Some(b"POST-222".to_vec())),
            (
                Some(b"POST-222".to_vec()),
                Some("postal_address_postal_code".to_owned()),
                "present".to_owned(),
                Some(b"CC".to_vec()),
                None,
                None,
            )
        );
        // Neither carrier. The absent status stands in the
        // status slot and the country code still lands in its
        // own slot, the shape a transposition of the two byte
        // slots cannot hide inside.
        assert_eq!(
            address_postal_code_result(Some(b"CC".to_vec()), None, None),
            (
                None,
                None,
                "absent".to_owned(),
                Some(b"CC".to_vec()),
                None,
                None
            )
        );
    }

    /// The pin for the component flags tuple the Round 63 audit
    /// named, seven booleans in one tuple with no type signal
    /// anywhere if two of them trade places. The battery gives
    /// every slot a distinct truth signature across its sets, so
    /// a transposition of any pair changes at least one expected
    /// row. The sets also pin the composite rules the tuple
    /// carries, that a premise counts as premise level only with
    /// no street number and no route beside it, that spanning
    /// takes two routes carrying text, and that the empty set
    /// is the one shape standing with no street level.
    #[test]
    fn address_component_flags_keeps_all_seven_slots_in_order() {
        let cases: Vec<FlagsCase> = vec![
            // The empty set. No street level is its only truth.
            (Vec::new(), (false, false, false, false, false, false, true)),
            // A street number alone.
            (
                vec![py_comp(Some("42"), None, &["street_number"])],
                (true, false, false, false, false, false, false),
            ),
            // One route carrying text.
            (
                vec![py_comp(Some("RouteText"), None, &["route"])],
                (false, true, false, false, false, false, false),
            ),
            // Two routes carrying text span.
            (
                vec![
                    py_comp(Some("RouteOne"), None, &["route"]),
                    py_comp(Some("RouteTwo"), None, &["route"]),
                ],
                (false, true, false, false, false, true, false),
            ),
            // Two routes where one carries no text do not span.
            (
                vec![
                    py_comp(Some("RouteOne"), None, &["route"]),
                    py_comp(None, None, &["route"]),
                ],
                (false, true, false, false, false, false, false),
            ),
            // A premise alone is premise level.
            (
                vec![py_comp(Some("PremiseText"), None, &["premise"])],
                (false, false, true, false, true, false, false),
            ),
            // A subpremise alone.
            (
                vec![py_comp(Some("SubText"), None, &["subpremise"])],
                (false, false, false, true, false, false, false),
            ),
            // A premise with a street number is not premise level.
            (
                vec![
                    py_comp(Some("PremiseText"), None, &["premise"]),
                    py_comp(Some("42"), None, &["street_number"]),
                ],
                (true, false, true, false, false, false, false),
            ),
            // A premise with a route is not premise level.
            (
                vec![
                    py_comp(Some("PremiseText"), None, &["premise"]),
                    py_comp(Some("RouteText"), None, &["route"]),
                ],
                (false, true, true, false, false, false, false),
            ),
            // A street number with a subpremise.
            (
                vec![
                    py_comp(Some("42"), None, &["street_number"]),
                    py_comp(Some("SubText"), None, &["subpremise"]),
                ],
                (true, false, false, true, false, false, false),
            ),
        ];
        for (components, expected) in cases {
            assert_eq!(address_component_flags(components), expected);
        }
    }
}
