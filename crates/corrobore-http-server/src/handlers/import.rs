// Copyright (c) 2026 AreDee-Bangs
// SPDX-License-Identifier: MIT
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
// THE SOFTWARE.
use std::{collections::BTreeMap, time::Duration};

use axum::{
    Extension, Json,
    extract::{Multipart, State},
};
#[cfg(test)]
use base64::{Engine as _, engine::general_purpose::STANDARD};
use corrobore_engine::{EngineError, EngineMutationContext};
use graph_core::{
    Confidence, EvidenceId, EvidenceInput, EvidenceRecordStore, EvidenceSourceType, Graph,
    GraphError, NodeId, NodeInput, PropertyValue, RecordStatus, RelationshipId, RelationshipInput,
    SessionId, WorkspaceId,
};
use graph_storage::{MAIN_BRANCH, TransitionCommitContext};
use opencti_adapter::{MappedRecord, OpenCtiAdapter};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    app::AppState,
    auth::{RequestIdentity, resolve_write_actor},
    error::ApiError,
    handlers::graph_history::{map_history_error, with_store},
};

// The STIX adapter owns the only public 0-100 to native 0-1 conversion. Keep
// this guidance shared by typed annotations and plain STIX object imports so
// tool builders receive one stable boundary contract.
const STIX_CONFIDENCE_GUIDANCE: &str =
    "STIX import confidence uses the 0..=100 scale; 90 is stored as native 0.9";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportStixRequest {
    /// Informational envelope metadata retained for legacy acceptance clients.
    /// Neither field changes import semantics or the evidence schema version.
    pub schema_version: Option<String>,
    pub description: Option<String>,
    pub bundle: Value,
    #[serde(default)]
    pub evidence: Option<ImportEvidenceEnvelope>,
    pub workspace_id: Option<String>,
    pub session_id: Option<String>,
    pub budget_ref: Option<String>,
    /// Write to this branch instead of `main` (it must exist). A branch per
    /// report keeps each report's values for a STIX id apart from the
    /// others'; `main` and the other branches are not touched.
    pub branch: Option<String>,
    /// Actor recorded on a branch commit (the authenticated actor wins).
    pub actor: Option<String>,
}

/// Versioned evidence/provenance extension for one STIX import transaction.
#[derive(Clone, Debug, Deserialize)]
pub struct ImportEvidenceEnvelope {
    pub schema_version: String,
    pub records: Vec<ImportEvidenceRecord>,
    pub annotations: BTreeMap<String, ImportRecordAnnotation>,
}

/// Caller-owned durable evidence record supplied alongside a STIX bundle.
#[derive(Clone, Debug, Deserialize)]
pub struct ImportEvidenceRecord {
    pub id: String,
    pub source_id: String,
    pub content_sha256: String,
    pub payload: String,
    pub locator: graph_core::EvidenceLocator,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub extractor_id: Option<String>,
    #[serde(default)]
    pub model_version: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
}

/// Native metadata to apply to one STIX object or relationship by STIX ID.
#[derive(Clone, Debug, Deserialize)]
pub struct ImportRecordAnnotation {
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ImportStixResponse {
    pub ok: bool,
    pub result: ImportStixResult,
}

#[derive(Debug, Serialize)]
pub struct ImportStixResult {
    pub processed_objects: usize,
    pub applied_mutations: usize,
    pub rejected_mutations: usize,
    pub errors: Vec<String>,
    pub outcomes: Vec<ImportObjectOutcome>,
    pub metrics: ImportMutationMetrics,
    /// The branch commit a branch import published (none when it changed
    /// nothing or was refused); `main` imports do not report one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_id: Option<String>,
}

/// Stable bounded result category for one requested STIX record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportOutcomeStatus {
    Created,
    Updated,
    Duplicate,
    Rejected,
    UnresolvedReference,
    Failed,
}

/// Canonically ordered result for one STIX identifier.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ImportObjectOutcome {
    pub id: String,
    pub record_type: String,
    pub status: ImportOutcomeStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

/// Fixed-cardinality import counters suitable for receipts and Prometheus.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ImportMutationMetrics {
    pub requested: usize,
    pub created: usize,
    pub updated: usize,
    pub duplicate: usize,
    pub rejected: usize,
    pub unresolved_reference: usize,
    pub failed: usize,
}

/// Cumulative fixed-cardinality STIX import counters exposed by `/metrics`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportRuntimeMetrics {
    pub requested: u64,
    pub created: u64,
    pub updated: u64,
    pub duplicate: u64,
    pub rejected: u64,
    pub unresolved_reference: u64,
    pub failed: u64,
}

impl ImportRuntimeMetrics {
    pub fn record(&mut self, metrics: &ImportMutationMetrics) {
        let bounded = |value: usize| u64::try_from(value).unwrap_or(u64::MAX);
        self.requested = self.requested.saturating_add(bounded(metrics.requested));
        self.created = self.created.saturating_add(bounded(metrics.created));
        self.updated = self.updated.saturating_add(bounded(metrics.updated));
        self.duplicate = self.duplicate.saturating_add(bounded(metrics.duplicate));
        self.rejected = self.rejected.saturating_add(bounded(metrics.rejected));
        self.unresolved_reference = self
            .unresolved_reference
            .saturating_add(bounded(metrics.unresolved_reference));
        self.failed = self.failed.saturating_add(bounded(metrics.failed));
    }
}

#[derive(Clone, Debug)]
struct ImportMutationReceipt {
    outcomes: Vec<ImportObjectOutcome>,
    metrics: ImportMutationMetrics,
}

pub async fn import_stix_bundle(
    State(state): State<AppState>,
    identity: Option<Extension<RequestIdentity>>,
    Json(payload): Json<ImportStixRequest>,
) -> Result<Json<ImportStixResponse>, ApiError> {
    if let Some(branch) = payload
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|branch| !branch.is_empty() && *branch != MAIN_BRANCH)
    {
        let actor = resolve_write_actor(identity.as_deref(), payload.actor)?
            .unwrap_or_else(|| state.config.memory_actor_id.clone());
        let result = import_bundle_on_branch(
            &state,
            branch.to_owned(),
            payload.bundle,
            payload.evidence,
            BranchImportContext {
                workspace_id: payload.workspace_id,
                session_id: payload.session_id,
                budget_ref: payload.budget_ref,
                actor,
            },
        )
        .await?;
        return Ok(Json(ImportStixResponse { ok: true, result }));
    }
    let result = import_bundle_with_evidence_context(
        &state,
        payload.bundle,
        payload.evidence,
        payload.workspace_id,
        payload.session_id,
        payload.budget_ref,
    )
    .await?;

    Ok(Json(ImportStixResponse { ok: true, result }))
}

async fn import_bundle_with_evidence_context(
    state: &AppState,
    bundle: Value,
    evidence: Option<ImportEvidenceEnvelope>,
    workspace_id: Option<String>,
    session_id: Option<String>,
    budget_ref: Option<String>,
) -> Result<ImportStixResult, ApiError> {
    let prepared = prepare_typed_import(bundle, evidence)?;
    let processed_objects = prepared.records.len();
    let workspace_id = workspace_id.unwrap_or_else(|| "workspace--http-default".to_owned());
    let session_id = session_id.unwrap_or_else(|| "session--http-import-stix".to_owned());
    let budget_ref = budget_ref.unwrap_or_else(|| "budget--http-import-stix".to_owned());
    let context = EngineMutationContext::new(workspace_id, session_id, budget_ref);
    let timeout = Duration::from_millis(state.config.request_timeout_ms);
    let engine = state.engine.clone();

    let receipt = tokio::time::timeout(
        timeout,
        tokio::task::spawn_blocking(move || {
            let mut locked = engine
                .lock()
                .map_err(|_| ApiError::internal("STATE_LOCK_FAILED", "engine lock poisoned"))?;
            locked
                .mutate_graph_atomically(context, move |graph| apply_typed_import(graph, prepared))
                .map_err(map_typed_import_error)
        }),
    )
    .await
    .map_err(|_| ApiError::timeout("REQUEST_TIMEOUT", "stix import timeout"))?
    .map_err(|error| ApiError::internal("TASK_JOIN_FAILED", error.to_string()))??;

    if let Ok(mut metrics) = state.stix_import_metrics.lock() {
        metrics.record(&receipt.metrics);
    }
    Ok(ImportStixResult {
        processed_objects,
        applied_mutations: receipt.metrics.created + receipt.metrics.updated,
        rejected_mutations: receipt.metrics.rejected
            + receipt.metrics.unresolved_reference
            + receipt.metrics.failed,
        errors: Vec::new(),
        outcomes: receipt.outcomes,
        metrics: receipt.metrics,
        commit_id: None,
    })
}

struct BranchImportContext {
    workspace_id: Option<String>,
    session_id: Option<String>,
    budget_ref: Option<String>,
    actor: String,
}

/// Import a bundle onto a branch other than `main`.
///
/// The bundle is applied to the branch head exactly as an import applies it
/// to `main` (same mapping, preflight, upsert by STIX id and outcomes), and
/// the changed records are published as one branch commit whose message
/// names the session and workspace. Evidence records are source material,
/// not assertions: they go to the shared evidence store (an identical record
/// is a no-op, a different one with the same id is refused) before the
/// branch commit, so the branch's records never refer to missing evidence.
/// Nothing is written when the bundle has an unresolved reference.
async fn import_bundle_on_branch(
    state: &AppState,
    branch: String,
    bundle: Value,
    evidence: Option<ImportEvidenceEnvelope>,
    context: BranchImportContext,
) -> Result<ImportStixResult, ApiError> {
    let prepared = prepare_typed_import(bundle, evidence)?;
    let processed_objects = prepared.records.len();
    let workspace_id = context
        .workspace_id
        .unwrap_or_else(|| "workspace--http-default".to_owned());
    let session_id = context
        .session_id
        .unwrap_or_else(|| "session--http-import-stix".to_owned());
    let budget_ref = context
        .budget_ref
        .unwrap_or_else(|| "budget--http-import-stix".to_owned());
    WorkspaceId::new(workspace_id.clone())
        .map_err(|error| ApiError::bad_request("INVALID_WORKSPACE_ID", error.to_string()))?;
    SessionId::new(session_id.clone())
        .map_err(|error| ApiError::bad_request("INVALID_SESSION_ID", error.to_string()))?;
    let timeout = Duration::from_millis(state.config.request_timeout_ms);

    // Refuse an unknown branch before writing any evidence.
    let known = branch.clone();
    with_store(state, move |store| {
        store
            .resolve_graph_ref(Some(&known), None)
            .map(|_| ())
            .map_err(map_history_error)
    })
    .await?;

    if !prepared.evidence.is_empty() {
        let evidence = prepared.evidence.clone();
        let engine = state.engine.clone();
        let mutation_context =
            EngineMutationContext::new(workspace_id.clone(), session_id.clone(), budget_ref);
        tokio::time::timeout(
            timeout,
            tokio::task::spawn_blocking(move || {
                let mut locked = engine
                    .lock()
                    .map_err(|_| ApiError::internal("STATE_LOCK_FAILED", "engine lock poisoned"))?;
                locked
                    .mutate_graph_atomically(mutation_context, move |graph| {
                        for input in evidence {
                            graph.create_evidence(input)?;
                        }
                        Ok(())
                    })
                    .map_err(map_typed_import_error)
            }),
        )
        .await
        .map_err(|_| ApiError::timeout("REQUEST_TIMEOUT", "stix import timeout"))?
        .map_err(|error| ApiError::internal("TASK_JOIN_FAILED", error.to_string()))??;
    }

    let message = format!("stix import · session {session_id} · workspace {workspace_id}");
    let actor = context.actor;
    let (receipt, commit_id) = tokio::time::timeout(
        timeout,
        with_store(state, move |store| {
            let head = store
                .resolve_graph_ref(Some(&branch), None)
                .map_err(map_history_error)?;
            let previous = store
                .load_commit_graph(&head, None)
                .map_err(map_history_error)?;
            let mut current = previous.clone();
            let receipt = apply_typed_import(&mut current, prepared)
                .map_err(|error| map_typed_import_error(EngineError::Graph(error)))?;
            if receipt.metrics.rejected
                + receipt.metrics.unresolved_reference
                + receipt.metrics.failed
                > 0
            {
                return Ok((receipt, None));
            }
            let commit = store
                .commit_branch_transition(
                    &branch,
                    &previous,
                    &current,
                    TransitionCommitContext {
                        actor: Some(actor),
                        message: Some(message),
                        ..TransitionCommitContext::default()
                    },
                    Some(&head),
                )
                .map_err(map_history_error)?;
            Ok((receipt, commit.map(|commit| commit.commit_id.to_string())))
        }),
    )
    .await
    .map_err(|_| ApiError::timeout("REQUEST_TIMEOUT", "stix import timeout"))??;

    if let Ok(mut metrics) = state.stix_import_metrics.lock() {
        metrics.record(&receipt.metrics);
    }
    Ok(ImportStixResult {
        processed_objects,
        applied_mutations: receipt.metrics.created + receipt.metrics.updated,
        rejected_mutations: receipt.metrics.rejected
            + receipt.metrics.unresolved_reference
            + receipt.metrics.failed,
        errors: Vec::new(),
        outcomes: receipt.outcomes,
        metrics: receipt.metrics,
        commit_id,
    })
}

#[derive(Clone, Debug)]
struct NativeImportAnnotation {
    evidence_refs: Vec<EvidenceId>,
    confidence: Option<Confidence>,
}

#[derive(Clone, Debug)]
struct PreparedTypedImport {
    records: Vec<MappedRecord>,
    evidence: Vec<EvidenceInput>,
    annotations: BTreeMap<String, NativeImportAnnotation>,
}

fn prepare_typed_import(
    bundle: Value,
    evidence: Option<ImportEvidenceEnvelope>,
) -> Result<PreparedTypedImport, ApiError> {
    let bundle_type = bundle
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !bundle_type.eq_ignore_ascii_case("bundle") {
        return Err(ApiError::bad_request(
            "INVALID_STIX_BUNDLE",
            "bundle.type must be 'bundle'",
        ));
    }
    let objects = bundle
        .get("objects")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ApiError::bad_request("INVALID_STIX_BUNDLE", "bundle.objects must be an array")
        })?;
    if objects.is_empty() {
        return Err(ApiError::bad_request(
            "INVALID_STIX_BUNDLE",
            "bundle.objects cannot be empty",
        ));
    }

    let adapter = OpenCtiAdapter::pinned();
    let records = objects
        .iter()
        .cloned()
        .map(|object| {
            adapter
                .map(object)
                .map_err(|error| ApiError::bad_request("INVALID_STIX_OBJECT", error.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut unique_payloads = BTreeMap::<String, Value>::new();
    for record in &records {
        let canonical_id = record.record_ref().canonical_id().to_owned();
        if let Some(existing) = unique_payloads.get(&canonical_id)
            && existing != record.raw()
        {
            return Err(ApiError::bad_request(
                "CONFLICTING_STIX_ID",
                format!("bundle contains conflicting records for STIX ID: {canonical_id}"),
            ));
        }
        unique_payloads.insert(canonical_id, record.raw().clone());
    }
    let canonical_ids = records
        .iter()
        .map(|record| record.record_ref().canonical_id().to_owned())
        .collect::<std::collections::BTreeSet<_>>();

    let Some(envelope) = evidence else {
        return Ok(PreparedTypedImport {
            records,
            evidence: Vec::new(),
            annotations: BTreeMap::new(),
        });
    };
    if envelope.schema_version != "1.0" {
        return Err(ApiError::bad_request(
            "UNSUPPORTED_EVIDENCE_SCHEMA_VERSION",
            "evidence.schema_version must be '1.0'",
        ));
    }

    let mut validation_store = EvidenceRecordStore::new();
    let mut evidence_inputs = Vec::with_capacity(envelope.records.len());
    for record in envelope.records {
        let evidence_id = EvidenceId::new(record.id)
            .map_err(|error| ApiError::bad_request("INVALID_EVIDENCE_ID", error.to_string()))?;
        let mut input = EvidenceInput::new(evidence_id, record.source_id, record.payload)
            .with_source_type(EvidenceSourceType::Document)
            .with_content_sha256(record.content_sha256)
            .with_locator(record.locator);
        if let Some(source_url) = record.source_url {
            input = input.with_source_url(source_url);
        }
        if let Some(extractor_id) = record.extractor_id {
            input = input.with_extractor_id(extractor_id);
        }
        if let Some(model_version) = record.model_version {
            input = input.with_model_version(model_version);
        }
        if let Some(language) = record.language {
            input = input.with_language(language);
        }
        validation_store
            .create_evidence(input.clone())
            .map_err(map_evidence_input_error)?;
        evidence_inputs.push(input);
    }

    let mut annotations = BTreeMap::new();
    for (stix_id, annotation) in envelope.annotations {
        if !canonical_ids.contains(&stix_id) {
            return Err(ApiError::bad_request(
                "ANNOTATION_TARGET_NOT_FOUND",
                format!("annotation target is not present in bundle: {stix_id}"),
            ));
        }
        if let Some(status) = annotation.status.as_deref()
            && status != "candidate"
        {
            return Err(ApiError::bad_request(
                "INVALID_IMPORT_STATUS",
                "import annotations may request only 'candidate' status",
            ));
        }
        let confidence = annotation
            .confidence
            .map(normalize_stix_confidence)
            .transpose()?;
        let evidence_refs = annotation
            .evidence_refs
            .into_iter()
            .map(|value| {
                EvidenceId::new(value).map_err(|error| {
                    ApiError::bad_request("INVALID_EVIDENCE_ID", error.to_string())
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        annotations.insert(
            stix_id,
            NativeImportAnnotation {
                evidence_refs,
                confidence,
            },
        );
    }

    Ok(PreparedTypedImport {
        records,
        evidence: evidence_inputs,
        annotations,
    })
}

fn map_evidence_input_error(error: GraphError) -> ApiError {
    let message = error.to_string();
    let code = if message.contains("conflicting evidence record") {
        "DUPLICATE_EVIDENCE_ID"
    } else if message.contains("content_sha256") {
        "INVALID_EVIDENCE_DIGEST"
    } else if message.contains("locator") {
        "INVALID_EVIDENCE_LOCATOR"
    } else {
        "INVALID_EVIDENCE_RECORD"
    };
    ApiError::bad_request(code, message)
}

fn normalize_stix_confidence(value: f64) -> Result<Confidence, ApiError> {
    if !value.is_finite() || !(0.0..=100.0).contains(&value) {
        return Err(ApiError::bad_request(
            "INVALID_STIX_CONFIDENCE",
            STIX_CONFIDENCE_GUIDANCE,
        ));
    }
    Confidence::new(value / 100.0)
        .map_err(|error| ApiError::bad_request("INVALID_STIX_CONFIDENCE", error.to_string()))
}

fn apply_typed_import(
    graph: &mut Graph,
    prepared: PreparedTypedImport,
) -> Result<ImportMutationReceipt, GraphError> {
    // Preflight evidence, duplicate identifiers and every relationship endpoint
    // before mutating the cloned graph. Any unresolved reference returns a full
    // bounded receipt while leaving the authoritative graph unchanged.
    //
    // Apply node-like records before relationships, compare the intended typed
    // state with the canonical current version, and emit created/updated/
    // duplicate outcomes in canonical STIX-ID order.
    let mut node_index = index_nodes_by_canonical_id(graph)?;
    let mut relationship_index = index_relationships_by_canonical_id(graph)?;
    let bundled_node_ids = prepared
        .records
        .iter()
        .filter(|record| matches!(record, MappedRecord::Object(_)))
        .map(|record| record.record_ref().canonical_id().to_owned())
        .collect::<std::collections::BTreeSet<_>>();

    let mut unresolved = BTreeMap::<String, String>::new();
    for record in &prepared.records {
        let MappedRecord::Relationship(relationship) = record else {
            continue;
        };
        for reference in [relationship.source_ref(), relationship.target_ref()] {
            if !bundled_node_ids.contains(reference) && !node_index.contains_key(reference) {
                unresolved
                    .entry(record.record_ref().canonical_id().to_owned())
                    .or_insert_with(|| reference.to_owned());
            }
        }
    }
    if !unresolved.is_empty() {
        let mut outcomes = prepared
            .records
            .iter()
            .map(|record| {
                let id = record.record_ref().canonical_id().to_owned();
                if let Some(reference) = unresolved.get(&id) {
                    ImportObjectOutcome {
                        id,
                        record_type: stix_record_type(record),
                        status: ImportOutcomeStatus::UnresolvedReference,
                        reference: Some(reference.clone()),
                        error_code: Some("UNRESOLVED_STIX_REFERENCE".to_owned()),
                    }
                } else {
                    ImportObjectOutcome {
                        id,
                        record_type: stix_record_type(record),
                        status: ImportOutcomeStatus::Rejected,
                        reference: None,
                        error_code: Some("ATOMIC_IMPORT_ABORTED".to_owned()),
                    }
                }
            })
            .collect::<Vec<_>>();
        canonicalize_outcomes(&mut outcomes);
        return Ok(receipt_from_outcomes(outcomes));
    }

    for input in prepared.evidence {
        graph.create_evidence(input)?;
    }
    for annotation in prepared.annotations.values() {
        for evidence_id in &annotation.evidence_refs {
            if graph.evidence_by_id(evidence_id).is_none() {
                return Err(GraphError::EvidenceNotFound(evidence_id.clone()));
            }
        }
    }

    let mut outcomes = Vec::with_capacity(prepared.records.len());
    let mut relationships = Vec::new();
    for record in prepared.records {
        let canonical_id = record.record_ref().canonical_id().to_owned();
        let raw = record.raw().clone();
        match record {
            MappedRecord::Object(object) => {
                let annotation = prepared.annotations.get(&canonical_id);
                let confidence = native_confidence(annotation, &raw)?;
                let input = decorate_node_input(object.to_node_input(), annotation, confidence);
                let status = if let Some(existing_id) = node_index.get(&canonical_id) {
                    let existing = graph
                        .get_node(existing_id)?
                        .ok_or_else(|| GraphError::NodeNotFound(existing_id.clone()))?;
                    if node_matches_import(&existing, &raw, annotation, confidence) {
                        ImportOutcomeStatus::Duplicate
                    } else {
                        graph.replace_node(existing_id, input)?;
                        ImportOutcomeStatus::Updated
                    }
                } else {
                    let node_id = graph.create_node(input)?;
                    node_index.insert(canonical_id.clone(), node_id);
                    ImportOutcomeStatus::Created
                };
                outcomes.push(ImportObjectOutcome {
                    id: canonical_id,
                    record_type: raw
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("object")
                        .to_owned(),
                    status,
                    reference: None,
                    error_code: None,
                });
            }
            relationship @ MappedRecord::Relationship(_) => relationships.push(relationship),
        }
    }

    for record in relationships {
        let canonical_id = record.record_ref().canonical_id().to_owned();
        let raw = record.raw().clone();
        let MappedRecord::Relationship(relationship) = record else {
            unreachable!("relationship partition contains only relationships")
        };
        let source = node_index
            .get(relationship.source_ref())
            .cloned()
            .expect("relationship endpoints were preflighted");
        let target = node_index
            .get(relationship.target_ref())
            .cloned()
            .expect("relationship endpoints were preflighted");
        let annotation = prepared.annotations.get(&canonical_id);
        let confidence = native_confidence(annotation, &raw)?;
        let input = relationship
            .to_relationship_input(source.clone(), target.clone())
            .map_err(|error| GraphError::InvalidPropertyValue(error.to_string()))?;
        let input = decorate_relationship_input(input, annotation, confidence);
        let status = if let Some(existing_id) = relationship_index.get(&canonical_id) {
            let existing = graph
                .get_relationship(existing_id)?
                .ok_or_else(|| GraphError::RelationshipNotFound(existing_id.clone()))?;
            if relationship_matches_import(
                &existing, &raw, &source, &target, annotation, confidence,
            ) {
                ImportOutcomeStatus::Duplicate
            } else {
                graph.replace_relationship(existing_id, input)?;
                ImportOutcomeStatus::Updated
            }
        } else {
            let relationship_id = graph.create_relationship(input)?;
            relationship_index.insert(canonical_id.clone(), relationship_id);
            ImportOutcomeStatus::Created
        };
        outcomes.push(ImportObjectOutcome {
            id: canonical_id,
            record_type: "relationship".to_owned(),
            status,
            reference: None,
            error_code: None,
        });
    }

    canonicalize_outcomes(&mut outcomes);
    Ok(receipt_from_outcomes(outcomes))
}

fn stix_record_type(record: &MappedRecord) -> String {
    record
        .raw()
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("object")
        .to_owned()
}

fn canonicalize_outcomes(outcomes: &mut [ImportObjectOutcome]) {
    outcomes.sort_by(|left, right| {
        left.id
            .cmp(&right.id)
            .then_with(|| left.record_type.cmp(&right.record_type))
    });
}

fn receipt_from_outcomes(outcomes: Vec<ImportObjectOutcome>) -> ImportMutationReceipt {
    let mut metrics = ImportMutationMetrics {
        requested: outcomes.len(),
        ..ImportMutationMetrics::default()
    };
    for outcome in &outcomes {
        match outcome.status {
            ImportOutcomeStatus::Created => metrics.created += 1,
            ImportOutcomeStatus::Updated => metrics.updated += 1,
            ImportOutcomeStatus::Duplicate => metrics.duplicate += 1,
            ImportOutcomeStatus::Rejected => metrics.rejected += 1,
            ImportOutcomeStatus::UnresolvedReference => metrics.unresolved_reference += 1,
            ImportOutcomeStatus::Failed => metrics.failed += 1,
        }
    }
    ImportMutationReceipt { outcomes, metrics }
}

fn node_matches_import(
    node: &graph_core::Node,
    raw: &Value,
    annotation: Option<&NativeImportAnnotation>,
    confidence: Option<Confidence>,
) -> bool {
    if node.property("opencti.raw") != Some(&PropertyValue::Json(raw.clone())) {
        return false;
    }

    // Import annotations can seed candidates, but they are not authoritative
    // over a later reviewed or exported state. Replaying the same source object
    // must not roll back supported confidence, evidence, or status corrections.
    node.status() != RecordStatus::Candidate
        || (node.confidence() == confidence
            && node.evidence_refs()
                == annotation
                    .map(|annotation| annotation.evidence_refs.as_slice())
                    .unwrap_or_default())
}

fn relationship_matches_import(
    relationship: &graph_core::Relationship,
    raw: &Value,
    source: &NodeId,
    target: &NodeId,
    annotation: Option<&NativeImportAnnotation>,
    confidence: Option<Confidence>,
) -> bool {
    relationship.source() == source
        && relationship.target() == target
        && relationship.property("opencti.raw") == Some(&PropertyValue::Json(raw.clone()))
        && (relationship.status() != RecordStatus::Candidate
            || (relationship.confidence() == confidence
                && relationship.evidence_refs()
                    == annotation
                        .map(|annotation| annotation.evidence_refs.as_slice())
                        .unwrap_or_default()))
}

fn native_confidence(
    annotation: Option<&NativeImportAnnotation>,
    raw: &Value,
) -> Result<Option<Confidence>, GraphError> {
    if let Some(confidence) = annotation.and_then(|annotation| annotation.confidence) {
        return Ok(Some(confidence));
    }
    let Some(value) = raw.get("confidence").and_then(Value::as_f64) else {
        return Ok(None);
    };
    if !value.is_finite() || !(0.0..=100.0).contains(&value) {
        return Err(GraphError::InvalidPropertyValue(
            STIX_CONFIDENCE_GUIDANCE.to_owned(),
        ));
    }
    Confidence::new(value / 100.0).map(Some)
}

fn decorate_node_input(
    mut input: NodeInput,
    annotation: Option<&NativeImportAnnotation>,
    confidence: Option<Confidence>,
) -> NodeInput {
    input = input.with_status(RecordStatus::Candidate);
    if let Some(confidence) = confidence {
        input = input.with_confidence(confidence);
    }
    if let Some(annotation) = annotation {
        for evidence_id in &annotation.evidence_refs {
            input = input.with_evidence_ref(evidence_id.clone());
        }
    }
    input
}

fn decorate_relationship_input(
    mut input: RelationshipInput,
    annotation: Option<&NativeImportAnnotation>,
    confidence: Option<Confidence>,
) -> RelationshipInput {
    input = input.with_status(RecordStatus::Candidate);
    if let Some(confidence) = confidence {
        input = input.with_confidence(confidence);
    }
    if let Some(annotation) = annotation {
        for evidence_id in &annotation.evidence_refs {
            input = input.with_evidence_ref(evidence_id.clone());
        }
    }
    input
}

fn index_nodes_by_canonical_id(graph: &Graph) -> Result<BTreeMap<String, NodeId>, GraphError> {
    let mut index = BTreeMap::new();
    for node in graph.list_nodes()? {
        if let Some(canonical_id) = canonical_id_property(
            node.property("opencti.canonical_id")
                .or_else(|| node.property("stix_id")),
        ) {
            index.insert(canonical_id, node.id().clone());
        }
    }
    Ok(index)
}

fn index_relationships_by_canonical_id(
    graph: &Graph,
) -> Result<BTreeMap<String, RelationshipId>, GraphError> {
    let mut index = BTreeMap::new();
    for relationship in graph.list_relationships()? {
        if let Some(canonical_id) = canonical_id_property(
            relationship
                .property("opencti.canonical_id")
                .or_else(|| relationship.property("stix_id")),
        ) {
            index.insert(canonical_id, relationship.id().clone());
        }
    }
    Ok(index)
}

fn canonical_id_property(value: Option<&PropertyValue>) -> Option<String> {
    match value {
        Some(PropertyValue::String(value)) => Some(value.clone()),
        _ => None,
    }
}

fn map_typed_import_error(error: EngineError) -> ApiError {
    match error {
        EngineError::InvalidConfiguration { field, reason } => {
            let code = match field {
                "workspace_id" => "INVALID_WORKSPACE_ID",
                "session_id" => "INVALID_SESSION_ID",
                "budget_ref" => "INVALID_BUDGET_REF",
                "mutation_policy" => "MUTATION_FORBIDDEN",
                _ => "INVALID_REQUEST",
            };
            ApiError::bad_request(code, reason)
        }
        EngineError::Graph(GraphError::EvidenceNotFound(evidence_id)) => ApiError::bad_request(
            "EVIDENCE_NOT_FOUND",
            format!(
                "referenced evidence does not exist: {}",
                evidence_id.as_str()
            ),
        ),
        EngineError::Graph(GraphError::InvalidPropertyValue(message))
            if message.contains("conflicting evidence record") =>
        {
            ApiError::bad_request("DUPLICATE_EVIDENCE_ID", message)
        }
        EngineError::Graph(GraphError::InvalidPropertyValue(message))
            if message.contains(STIX_CONFIDENCE_GUIDANCE) =>
        {
            ApiError::bad_request("INVALID_STIX_CONFIDENCE", message)
        }
        other => ApiError::bad_request(
            "TYPED_STIX_IMPORT_FAILED",
            format!("typed STIX import failed: {other}"),
        ),
    }
}

pub async fn import_stix_bundle_file(
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<Json<ImportStixResponse>, ApiError> {
    let mut bundle: Option<Value> = None;
    let mut workspace_id: Option<String> = None;
    let mut session_id: Option<String> = None;
    let mut budget_ref: Option<String> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|error| ApiError::bad_request("INVALID_MULTIPART", error.to_string()))?
    {
        let name = field.name().unwrap_or_default().to_owned();

        match name.as_str() {
            "file" => {
                let filename = field.file_name().unwrap_or_default().to_owned();
                if !filename.is_empty() && !has_supported_stix_extension(&filename) {
                    return Err(ApiError::bad_request(
                        "UNSUPPORTED_FILE_EXTENSION",
                        "file must use .json or .stix extension",
                    ));
                }

                let bytes = field.bytes().await.map_err(|error| {
                    ApiError::bad_request("INVALID_MULTIPART", error.to_string())
                })?;

                let parsed = serde_json::from_slice::<Value>(&bytes).map_err(|error| {
                    ApiError::bad_request("INVALID_STIX_FILE", error.to_string())
                })?;
                bundle = Some(parsed);
            }
            "workspace_id" => {
                let value = field.text().await.map_err(|error| {
                    ApiError::bad_request("INVALID_MULTIPART", error.to_string())
                })?;
                if !value.trim().is_empty() {
                    workspace_id = Some(value.trim().to_owned());
                }
            }
            "session_id" => {
                let value = field.text().await.map_err(|error| {
                    ApiError::bad_request("INVALID_MULTIPART", error.to_string())
                })?;
                if !value.trim().is_empty() {
                    session_id = Some(value.trim().to_owned());
                }
            }
            "budget_ref" => {
                let value = field.text().await.map_err(|error| {
                    ApiError::bad_request("INVALID_MULTIPART", error.to_string())
                })?;
                if !value.trim().is_empty() {
                    budget_ref = Some(value.trim().to_owned());
                }
            }
            _ => {
                return Err(ApiError::bad_request(
                    "UNKNOWN_IMPORT_FIELD",
                    format!(
                        "unsupported multipart field {name}; candidate submissions use /v1/import/candidates"
                    ),
                ));
            }
        }
    }

    let bundle = bundle.ok_or_else(|| {
        ApiError::bad_request("MISSING_FILE_FIELD", "multipart field 'file' is required")
    })?;

    let result =
        import_bundle_with_context(&state, bundle, workspace_id, session_id, budget_ref).await?;

    Ok(Json(ImportStixResponse { ok: true, result }))
}

pub(crate) async fn import_bundle_with_context(
    state: &AppState,
    bundle: Value,
    workspace_id: Option<String>,
    session_id: Option<String>,
    budget_ref: Option<String>,
) -> Result<ImportStixResult, ApiError> {
    import_bundle_with_evidence_context(state, bundle, None, workspace_id, session_id, budget_ref)
        .await
}

fn has_supported_stix_extension(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    lower.ends_with(".json") || lower.ends_with(".stix")
}

#[cfg(test)]
mod evidence_aware_tests {
    use std::{
        collections::HashMap,
        fs,
        path::{Path, PathBuf},
        time::{SystemTime, UNIX_EPOCH},
    };

    use axum::{Json, extract::State};
    use graph_core::{EvidenceId, PropertyValue, RecordStatus};
    use serde_json::json;

    use super::{
        ImportOutcomeStatus, ImportStixRequest, import_bundle_with_context, import_stix_bundle,
    };
    use crate::{app::AppState, config::ServerConfig};

    fn test_state() -> AppState {
        let config = ServerConfig::from_map(&HashMap::from([(
            "CORROBORE_HTTP_AUTH_TOKEN".to_owned(),
            "token-123".to_owned(),
        )]))
        .expect("test config should parse");
        AppState::new(config).expect("test state should initialize")
    }

    fn unique_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("corrobore-{label}-{nanos}"))
    }

    fn persistent_state(storage: &Path, sessions: &Path) -> AppState {
        let config = ServerConfig::from_map(&HashMap::from([
            (
                "CORROBORE_HTTP_AUTH_TOKEN".to_owned(),
                "token-123".to_owned(),
            ),
            (
                "CORROBORE_HTTP_SESSION_STORE_DIR".to_owned(),
                sessions.display().to_string(),
            ),
            ("CORROBORE_STORAGE_MODE".to_owned(), "persistent".to_owned()),
            (
                "CORROBORE_STORAGE_DIR".to_owned(),
                storage.display().to_string(),
            ),
        ]))
        .expect("persistent test config should parse");
        AppState::new(config).expect("persistent state should initialize")
    }

    // Regression: the legacy scalar-Cypher route stored STIX confidence
    // as a generic property. Typed import must normalize it into native graph
    // metadata while preserving the complete raw object and candidate status.
    #[tokio::test]
    async fn plain_stix_import_uses_native_candidate_metadata_and_typed_raw_json() {
        let state = test_state();
        let raw = json!({
            "type": "threat-actor",
            "id": "threat-actor--typed-import-1",
            "name": "Typed actor",
            "confidence": 50,
            "aliases": ["TA-1", "Typed actor alias"],
            "x_nested": {"active": true, "score": 7}
        });

        import_bundle_with_context(
            &state,
            json!({"type": "bundle", "objects": [raw.clone()]}),
            None,
            None,
            None,
        )
        .await
        .expect("plain STIX import should succeed");

        let engine = state.engine.lock().expect("engine lock should succeed");
        let nodes = engine
            .graph()
            .list_nodes()
            .expect("nodes should be readable");
        let node = nodes
            .iter()
            .find(|node| {
                node.property("opencti.canonical_id")
                    == Some(&PropertyValue::String(
                        "threat-actor--typed-import-1".to_owned(),
                    ))
            })
            .expect("typed OpenCTI node should exist");

        assert_eq!(node.status(), RecordStatus::Candidate);
        assert_eq!(
            node.confidence().map(|confidence| confidence.value()),
            Some(0.5)
        );
        assert!(node.evidence_refs().is_empty());
        assert_eq!(
            node.property("opencti.raw"),
            Some(&PropertyValue::Json(raw))
        );
    }

    fn evidence_aware_payload() -> serde_json::Value {
        json!({
            "bundle": {
                "type": "bundle",
                "objects": [{
                    "type": "threat-actor",
                    "id": "threat-actor--evidence-aware-1",
                    "name": "Grounded actor",
                    "confidence": 90,
                    "aliases": ["Grounded", "TA-G"],
                    "created": "2026-01-02T03:04:05Z",
                    "object_marking_refs": ["marking-definition--tlp-amber"],
                    "hashes": {"SHA-256": "abc123"},
                    "extensions": {"extension-definition--demo": {"enabled": true}}
                }]
            },
            "evidence": {
                "schema_version": "1.0",
                "records": [{
                    "id": "evidence--apt-k-47-p7-paragraph-2",
                    "source_id": "document--apt-k-47",
                    "content_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "payload": "Grounding excerpt",
                    "locator": {"type": "paragraph", "page": 7, "paragraph": 2}
                }],
                "annotations": {
                    "threat-actor--evidence-aware-1": {
                        "evidence_refs": ["evidence--apt-k-47-p7-paragraph-2"],
                        "confidence": 50,
                        "status": "candidate"
                    }
                }
            }
        })
    }

    #[tokio::test]
    async fn evidence_aware_import_persists_native_metadata_and_is_idempotent() {
        let state = test_state();
        let request: ImportStixRequest = serde_json::from_value(evidence_aware_payload())
            .expect("evidence-aware request should deserialize");
        let _ = import_stix_bundle(State(state.clone()), None, Json(request))
            .await
            .expect("evidence-aware import should succeed");

        let replay: ImportStixRequest = serde_json::from_value(evidence_aware_payload())
            .expect("replay request should deserialize");
        let _ = import_stix_bundle(State(state.clone()), None, Json(replay))
            .await
            .expect("idempotent replay should succeed");

        let evidence_id = EvidenceId::new("evidence--apt-k-47-p7-paragraph-2")
            .expect("evidence id should be valid");
        let engine = state.engine.lock().expect("engine lock should succeed");
        let graph = engine.graph();
        let nodes = graph.list_nodes().expect("nodes should be readable");
        assert_eq!(nodes.len(), 1, "replay must preserve one native node");
        let node = &nodes[0];
        assert_eq!(node.status(), RecordStatus::Candidate);
        assert_eq!(
            node.confidence().map(|confidence| confidence.value()),
            Some(0.5)
        );
        assert_eq!(node.evidence_refs(), std::slice::from_ref(&evidence_id));
        assert_eq!(
            graph.evidence_count(),
            1,
            "replay must not duplicate evidence"
        );
        let evidence = graph
            .evidence_by_id(&evidence_id)
            .expect("evidence should remain addressable");
        assert_eq!(evidence.source_ref(), "document--apt-k-47");
        assert_eq!(
            evidence.content_sha256(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(
            node.property("opencti.field.aliases"),
            Some(&PropertyValue::StringList(vec![
                "Grounded".to_owned(),
                "TA-G".to_owned(),
            ]))
        );
        assert!(matches!(
            node.property("opencti.field.extensions"),
            Some(PropertyValue::Json(_))
        ));
    }

    #[tokio::test]
    async fn invalid_evidence_reference_rejects_the_whole_import() {
        let state = test_state();
        let mut payload = evidence_aware_payload();
        payload["evidence"]["annotations"]["threat-actor--evidence-aware-1"]["evidence_refs"] =
            json!(["evidence--missing"]);
        let request: ImportStixRequest =
            serde_json::from_value(payload).expect("request should deserialize");

        let error = import_stix_bundle(State(state.clone()), None, Json(request))
            .await
            .expect_err("missing referenced evidence must fail");

        assert_eq!(error.code, "EVIDENCE_NOT_FOUND");
        let engine = state.engine.lock().expect("engine lock should succeed");
        assert!(
            engine
                .graph()
                .list_nodes()
                .expect("nodes should be readable")
                .is_empty(),
            "invalid requests must not leave partial state"
        );
        assert_eq!(engine.graph().evidence_count(), 0);
    }

    #[tokio::test]
    async fn conflicting_duplicate_evidence_and_authoritative_status_are_rejected_atomically() {
        let state = test_state();
        let mut duplicate = evidence_aware_payload();
        let mut conflicting = duplicate["evidence"]["records"][0].clone();
        conflicting["payload"] = json!("Conflicting excerpt");
        duplicate["evidence"]["records"]
            .as_array_mut()
            .expect("records should be an array")
            .push(conflicting);
        let duplicate_request: ImportStixRequest =
            serde_json::from_value(duplicate).expect("request should deserialize");
        let duplicate_error =
            import_stix_bundle(State(state.clone()), None, Json(duplicate_request))
                .await
                .expect_err("conflicting duplicate evidence must fail");
        assert_eq!(duplicate_error.code, "DUPLICATE_EVIDENCE_ID");

        let mut authoritative = evidence_aware_payload();
        authoritative["evidence"]["annotations"]["threat-actor--evidence-aware-1"]["status"] =
            json!("exported");
        let authoritative_request: ImportStixRequest =
            serde_json::from_value(authoritative).expect("request should deserialize");
        let status_error =
            import_stix_bundle(State(state.clone()), None, Json(authoritative_request))
                .await
                .expect_err("payload must not assert exported authority");
        assert_eq!(status_error.code, "INVALID_IMPORT_STATUS");

        let engine = state.engine.lock().expect("engine lock should succeed");
        assert!(
            engine
                .graph()
                .list_nodes()
                .expect("nodes should load")
                .is_empty()
        );
        assert_eq!(engine.graph().evidence_count(), 0);
    }

    #[tokio::test]
    async fn invalid_locator_and_confidence_are_stable_atomic_errors() {
        let state = test_state();
        let mut invalid_locator = evidence_aware_payload();
        invalid_locator["evidence"]["records"][0]["locator"] =
            json!({"type": "paragraph", "page": 0, "paragraph": 2});
        let request: ImportStixRequest =
            serde_json::from_value(invalid_locator).expect("request should deserialize");
        let locator_error = import_stix_bundle(State(state.clone()), None, Json(request))
            .await
            .expect_err("zero-based page must fail");
        assert_eq!(locator_error.code, "INVALID_EVIDENCE_LOCATOR");

        let mut invalid_confidence = evidence_aware_payload();
        invalid_confidence["evidence"]["annotations"]["threat-actor--evidence-aware-1"]["confidence"] =
            json!(101);
        let request: ImportStixRequest =
            serde_json::from_value(invalid_confidence).expect("request should deserialize");
        let confidence_error = import_stix_bundle(State(state.clone()), None, Json(request))
            .await
            .expect_err("out-of-range confidence must fail");
        assert_eq!(confidence_error.code, "INVALID_STIX_CONFIDENCE");
        assert!(
            confidence_error
                .message
                .contains("STIX import confidence uses the 0..=100 scale")
        );
        assert!(
            confidence_error
                .message
                .contains("90 is stored as native 0.9")
        );

        let engine = state.engine.lock().expect("engine lock should succeed");
        assert!(
            engine
                .graph()
                .list_nodes()
                .expect("nodes should load")
                .is_empty()
        );
        assert_eq!(engine.graph().evidence_count(), 0);
    }

    #[tokio::test]
    async fn evidence_records_survive_persistent_engine_restart() {
        let storage = unique_dir("typed-import-storage");
        let sessions = unique_dir("typed-import-sessions");
        {
            let state = persistent_state(&storage, &sessions);
            let request: ImportStixRequest = serde_json::from_value(evidence_aware_payload())
                .expect("request should deserialize");
            let _ = import_stix_bundle(State(state.clone()), None, Json(request))
                .await
                .expect("persistent import should succeed");
        }

        let restored = persistent_state(&storage, &sessions);
        let evidence_id = EvidenceId::new("evidence--apt-k-47-p7-paragraph-2")
            .expect("evidence id should be valid");
        let mut engine = restored.engine.lock().expect("engine lock should succeed");
        engine
            .read("MATCH (n) RETURN n")
            .expect("persistent projection should hydrate");
        assert_eq!(engine.graph().evidence_count(), 1);
        assert!(engine.graph().evidence_by_id(&evidence_id).is_some());
        let node = engine
            .graph()
            .list_nodes()
            .expect("nodes should load")
            .into_iter()
            .next()
            .expect("typed node should survive restart");
        assert_eq!(node.evidence_refs(), &[evidence_id]);
        drop(engine);
        drop(restored);
        let _ = fs::remove_dir_all(storage);
        let _ = fs::remove_dir_all(sessions);
    }

    #[tokio::test]
    async fn relationship_annotations_use_native_typed_metadata() {
        let state = test_state();
        let payload = json!({
            "bundle": {
                "type": "bundle",
                "objects": [
                    {"type": "identity", "id": "identity--source", "name": "Source"},
                    {"type": "identity", "id": "identity--target", "name": "Target"},
                    {
                        "type": "relationship",
                        "id": "relationship--grounded-1",
                        "relationship_type": "related-to",
                        "source_ref": "identity--source",
                        "target_ref": "identity--target",
                        "confidence": 75
                    }
                ]
            },
            "evidence": {
                "schema_version": "1.0",
                "records": [{
                    "id": "evidence--relationship-1",
                    "source_id": "document--relationship-test",
                    "content_sha256": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                    "payload": "Source is related to target",
                    "locator": {"type": "table_cell", "page": 3, "table": 1, "row": 2, "column": 4}
                }],
                "annotations": {
                    "relationship--grounded-1": {
                        "evidence_refs": ["evidence--relationship-1"],
                        "confidence": 90,
                        "status": "candidate"
                    }
                }
            }
        });
        let request: ImportStixRequest =
            serde_json::from_value(payload).expect("request should deserialize");
        let _ = import_stix_bundle(State(state.clone()), None, Json(request))
            .await
            .expect("relationship import should succeed");

        let evidence_id =
            EvidenceId::new("evidence--relationship-1").expect("evidence id should be valid");
        let engine = state.engine.lock().expect("engine lock should succeed");
        let relationships = engine
            .graph()
            .list_relationships()
            .expect("relationships should load");
        assert_eq!(relationships.len(), 1);
        assert_eq!(relationships[0].status(), RecordStatus::Candidate);
        assert_eq!(
            relationships[0]
                .confidence()
                .map(|confidence| confidence.value()),
            Some(0.9)
        );
        assert_eq!(relationships[0].evidence_refs(), &[evidence_id]);
        assert!(matches!(
            relationships[0].property("opencti.raw"),
            Some(PropertyValue::Json(_))
        ));
    }

    #[tokio::test]
    async fn relationship_native_metadata_survives_persistent_restart() {
        let storage = unique_dir("relationship-restart-storage");
        let sessions = unique_dir("relationship-restart-sessions");
        let payload = json!({
            "bundle": {
                "type": "bundle",
                "objects": [
                    {"type": "identity", "id": "identity--restart-source", "name": "Source"},
                    {"type": "identity", "id": "identity--restart-target", "name": "Target"},
                    {
                        "type": "relationship",
                        "id": "relationship--restart-grounded",
                        "relationship_type": "uses",
                        "source_ref": "identity--restart-source",
                        "target_ref": "identity--restart-target"
                    }
                ]
            },
            "evidence": {
                "schema_version": "1.0",
                "records": [{
                    "id": "evidence--restart-relationship",
                    "source_id": "document--restart",
                    "content_sha256": "abababababababababababababababababababababababababababababababab",
                    "payload": "Restart relationship evidence",
                    "locator": {"type": "page", "page": 2}
                }],
                "annotations": {
                    "relationship--restart-grounded": {
                        "evidence_refs": ["evidence--restart-relationship"],
                        "confidence": 65,
                        "status": "candidate"
                    }
                }
            }
        });
        {
            let state = persistent_state(&storage, &sessions);
            let request: ImportStixRequest = serde_json::from_value(payload)
                .expect("persistent relationship request should deserialize");
            let _ = import_stix_bundle(State(state), None, Json(request))
                .await
                .expect("persistent relationship import should succeed");
        }

        let restored = persistent_state(&storage, &sessions);
        let mut engine = restored.engine.lock().expect("engine lock should succeed");
        engine
            .read("MATCH (n)-[r]->(m) RETURN n, r, m")
            .expect("persistent relationship projection should hydrate");
        let relationships = engine
            .graph()
            .list_relationships()
            .expect("relationships should load");
        assert_eq!(relationships.len(), 1);
        assert_eq!(relationships[0].status(), RecordStatus::Candidate);
        assert_eq!(
            relationships[0]
                .confidence()
                .map(|confidence| confidence.value()),
            Some(0.65)
        );
        assert_eq!(
            relationships[0].evidence_refs()[0].as_str(),
            "evidence--restart-relationship"
        );
        drop(engine);
        drop(restored);
        let _ = fs::remove_dir_all(storage);
        let _ = fs::remove_dir_all(sessions);
    }

    fn dependency_safe_bundle(relationship_first: bool) -> serde_json::Value {
        let source =
            json!({"type": "identity", "id": "identity--receipt-source", "name": "Source"});
        let target =
            json!({"type": "identity", "id": "identity--receipt-target", "name": "Target"});
        let relationship = json!({
            "type": "relationship",
            "id": "relationship--receipt-1",
            "relationship_type": "related-to",
            "source_ref": "identity--receipt-source",
            "target_ref": "identity--receipt-target"
        });
        let objects = if relationship_first {
            vec![relationship, source, target]
        } else {
            vec![source, target, relationship]
        };
        json!({"type": "bundle", "objects": objects})
    }

    #[tokio::test]
    async fn receipt_is_order_independent_and_replay_is_explicitly_duplicate() {
        let relationship_first = test_state();
        let node_first = test_state();

        let reversed = import_bundle_with_context(
            &relationship_first,
            dependency_safe_bundle(true),
            None,
            None,
            None,
        )
        .await
        .expect("relationship-first bundle should succeed");
        let ordered = import_bundle_with_context(
            &node_first,
            dependency_safe_bundle(false),
            None,
            None,
            None,
        )
        .await
        .expect("node-first bundle should succeed");

        assert_eq!(
            serde_json::to_value(&reversed).expect("reversed receipt should serialize"),
            serde_json::to_value(&ordered).expect("ordered receipt should serialize"),
            "receipt must be canonical rather than input-order dependent"
        );
        assert_eq!(reversed.metrics.requested, 3);
        assert_eq!(reversed.metrics.created, 3);
        assert_eq!(reversed.metrics.updated, 0);
        assert_eq!(reversed.applied_mutations, 3);

        let replay = import_bundle_with_context(
            &relationship_first,
            dependency_safe_bundle(false),
            None,
            None,
            None,
        )
        .await
        .expect("idempotent replay should succeed");
        assert_eq!(replay.metrics.duplicate, 3);
        assert_eq!(replay.applied_mutations, 0);
        assert!(
            replay
                .outcomes
                .iter()
                .all(|outcome| outcome.status == ImportOutcomeStatus::Duplicate)
        );
        let engine = relationship_first
            .engine
            .lock()
            .expect("engine lock should succeed");
        assert_eq!(
            engine
                .graph()
                .list_nodes()
                .expect("nodes should load")
                .len(),
            2
        );
        assert_eq!(
            engine
                .graph()
                .list_relationships()
                .expect("relationships should load")
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn unresolved_endpoint_returns_accountable_receipt_without_partial_commit() {
        let state = test_state();
        let bundle = json!({
            "type": "bundle",
            "objects": [
                {"type": "identity", "id": "identity--would-be-partial", "name": "Not committed"},
                {
                    "type": "relationship",
                    "id": "relationship--missing-target",
                    "relationship_type": "related-to",
                    "source_ref": "identity--would-be-partial",
                    "target_ref": "identity--missing"
                }
            ]
        });

        let receipt = import_bundle_with_context(&state, bundle, None, None, None)
            .await
            .expect("unresolved references should return a bounded receipt");
        assert_eq!(receipt.applied_mutations, 0);
        assert_eq!(receipt.metrics.requested, 2);
        assert_eq!(receipt.metrics.unresolved_reference, 1);
        let unresolved = receipt
            .outcomes
            .iter()
            .find(|outcome| outcome.id == "relationship--missing-target")
            .expect("relationship outcome should be present");
        assert_eq!(unresolved.status, ImportOutcomeStatus::UnresolvedReference);
        assert_eq!(unresolved.reference.as_deref(), Some("identity--missing"));
        assert!(
            state
                .engine
                .lock()
                .expect("engine lock should succeed")
                .graph()
                .list_nodes()
                .expect("nodes should load")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn thirty_relationships_are_exact_and_can_target_existing_nodes() {
        let state = test_state();
        let nodes = (0..6)
            .map(|index| {
                json!({
                    "type": "identity",
                    "id": format!("identity--matrix-{index}"),
                    "name": format!("Identity {index}")
                })
            })
            .collect::<Vec<_>>();
        import_bundle_with_context(
            &state,
            json!({"type": "bundle", "objects": nodes}),
            None,
            None,
            None,
        )
        .await
        .expect("endpoint nodes should import");

        let mut relationships = Vec::new();
        for source in 0..6 {
            for target in 0..6 {
                if source == target {
                    continue;
                }
                relationships.push(json!({
                    "type": "relationship",
                    "id": format!("relationship--matrix-{source}-{target}"),
                    "relationship_type": if (source + target) % 2 == 0 { "uses" } else { "related-to" },
                    "source_ref": format!("identity--matrix-{source}"),
                    "target_ref": format!("identity--matrix-{target}")
                }));
            }
        }
        relationships.reverse();
        let receipt = import_bundle_with_context(
            &state,
            json!({"type": "bundle", "objects": relationships}),
            None,
            None,
            None,
        )
        .await
        .expect("relationship-only bundle should resolve canonical endpoints");

        assert_eq!(receipt.metrics.requested, 30);
        assert_eq!(receipt.metrics.created, 30);
        let engine = state.engine.lock().expect("engine lock should succeed");
        let stored = engine
            .graph()
            .list_relationships()
            .expect("relationships should load");
        assert_eq!(stored.len(), 30);
        let distinct_ids = stored
            .iter()
            .filter_map(
                |relationship| match relationship.property("opencti.canonical_id") {
                    Some(PropertyValue::String(value)) => Some(value.clone()),
                    _ => None,
                },
            )
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(distinct_ids.len(), 30);
        assert!(stored.iter().all(|relationship| {
            matches!(relationship.rel_type().as_str(), "uses" | "related-to")
        }));
    }

    #[tokio::test]
    async fn conflicting_stix_ids_fail_preflight_and_reference_arrays_remain_typed() {
        let state = test_state();
        let conflict = json!({
            "type": "bundle",
            "objects": [
                {"type": "identity", "id": "identity--conflict", "name": "First"},
                {"type": "identity", "id": "identity--conflict", "name": "Second"}
            ]
        });
        let error = import_bundle_with_context(&state, conflict, None, None, None)
            .await
            .expect_err("conflicting canonical IDs must fail before commit");
        assert_eq!(error.code, "CONFLICTING_STIX_ID");
        assert!(
            state
                .engine
                .lock()
                .expect("engine lock should succeed")
                .graph()
                .list_nodes()
                .expect("nodes should load")
                .is_empty()
        );

        let report = json!({
            "type": "report",
            "id": "report--reference-policy",
            "name": "Reference policy",
            "created_by_ref": "identity--external-creator",
            "object_marking_refs": ["marking-definition--external"],
            "object_refs": ["indicator--external", "malware--external"]
        });
        import_bundle_with_context(
            &state,
            json!({"type": "bundle", "objects": [report.clone()]}),
            None,
            None,
            None,
        )
        .await
        .expect("non-endpoint references should remain external typed fields");
        let engine = state.engine.lock().expect("engine lock should succeed");
        let node = engine
            .graph()
            .list_nodes()
            .expect("nodes should load")
            .remove(0);
        assert_eq!(
            node.property("opencti.raw"),
            Some(&PropertyValue::Json(report))
        );
        assert!(matches!(
            node.property("opencti.field.object_refs"),
            Some(PropertyValue::StringList(values)) if values.len() == 2
        ));
    }
}

#[cfg(test)]
fn build_query_for_object(object: &Value) -> Result<String, ApiError> {
    let object_type = object
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("INVALID_STIX_OBJECT", "object.type is required"))?;
    let mapped = OpenCtiAdapter::pinned()
        .map(object.clone())
        .map_err(|error| ApiError::bad_request("INVALID_STIX_OBJECT", error.to_string()))?;
    // The MVP Cypher SET parser separates assignments on commas without
    // interpreting quoted JSON. Base64 keeps the lossless payload scalar until
    // the HTTP importer can write typed `PropertyValue::Json` directly.
    let raw = STANDARD.encode(object.to_string());
    let mapping_version = mapped.mapping_version();
    let mapping_version = format!("{}.{}", mapping_version.major, mapping_version.minor);

    if let MappedRecord::Relationship(relationship) = &mapped {
        let relationship_id = escape_cypher_string(required_str_field(object, "id")?);
        let source_ref = escape_cypher_string(relationship.source_ref());
        let target_ref = escape_cypher_string(relationship.target_ref());
        let relationship_label = sanitize_relationship_type(relationship.relationship_type());
        let family = mapped.family().as_str();

        return Ok(format!(
            "MATCH (source {{stix_id: '{source_ref}'}}) MATCH (target {{stix_id: '{target_ref}'}}) MERGE (source)-[r:{relationship_label}]->(target) SET r.stix_id = '{relationship_id}', r.opencti_raw = '{raw}', r.opencti_raw_encoding = 'base64-json', r.opencti_type = '{object_type}', r.opencti_family = '{family}', r.opencti_mapping_version = '{mapping_version}' RETURN r"
        ));
    }

    let stix_id = escape_cypher_string(required_str_field(object, "id")?);
    let label = map_stix_type_to_label(object_type);
    let family = mapped.family().as_str();
    let mut query = format!("MERGE (n:{label} {{stix_id: '{stix_id}'}})");
    let mut assignments = vec![
        format!("n.opencti_raw = '{raw}'"),
        "n.opencti_raw_encoding = 'base64-json'".to_owned(),
        format!("n.opencti_type = '{}'", escape_cypher_string(object_type)),
        format!("n.opencti_family = '{family}'"),
        format!("n.opencti_mapping_version = '{mapping_version}'"),
    ];

    if let Some(name) = object.get("name").and_then(Value::as_str) {
        assignments.push(format!("n.name = '{}'", escape_cypher_string(name)));
    }

    query.push_str(&format!(" SET {}", assignments.join(", ")));
    query.push_str(" RETURN n");
    Ok(query)
}

#[cfg(test)]
fn required_str_field<'a>(object: &'a Value, field: &'static str) -> Result<&'a str, ApiError> {
    object.get(field).and_then(Value::as_str).ok_or_else(|| {
        ApiError::bad_request("INVALID_STIX_OBJECT", format!("object.{field} is required"))
    })
}

#[cfg(test)]
fn map_stix_type_to_label(object_type: &str) -> &'static str {
    match object_type.to_ascii_lowercase().as_str() {
        "threat-actor" | "intrusion-set" => "ThreatActor",
        "indicator" => "Indicator",
        "malware" => "Malware",
        "tool" => "Tool",
        "campaign" => "Campaign",
        "infrastructure" => "Infrastructure",
        "vulnerability" => "Vulnerability",
        "identity" => "Identity",
        "location" => "Location",
        "report" => "Report",
        _ => "OpenCtiObject",
    }
}

#[cfg(test)]
fn sanitize_relationship_type(value: &str) -> String {
    let mut normalized = value
        .to_ascii_uppercase()
        .chars()
        .map(|ch| match ch {
            'A'..='Z' | '0'..='9' => ch,
            _ => '_',
        })
        .collect::<String>();

    if normalized.is_empty() {
        normalized = "RELATED_TO".to_owned();
    }

    normalized
}

#[cfg(test)]
fn escape_cypher_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

#[cfg(test)]
mod tests {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use corrobore_engine::{CorroboreEngine, CypherResponseStatus};
    use graph_core::PropertyValue;
    use serde_json::json;

    use super::build_query_for_object;

    #[test]
    fn unknown_opencti_type_uses_generic_label_and_preserves_raw_record() {
        let raw = json!({
            "type": "future-opencti-type",
            "id": "future-opencti-type--1",
            "x_future": {"nested": [true, 42]}
        });

        let query = build_query_for_object(&raw).expect("future type should map generically");

        assert!(query.contains("MERGE (n:OpenCtiObject"));
        assert!(!query.contains("MERGE (n:Identity"));
        assert!(query.contains("n.opencti_raw"));
        assert!(query.contains("n.opencti_raw_encoding = 'base64-json'"));
        assert!(query.contains("n.opencti_mapping_version = '1.0'"));

        let mut engine = CorroboreEngine::strict_default();
        let response = engine
            .write(&query)
            .expect("generated query should execute");
        assert_eq!(response.status, CypherResponseStatus::Success);
        let nodes = engine
            .graph()
            .list_nodes()
            .expect("generated query should create one graph node");
        assert_eq!(nodes.len(), 1, "query={query}; response={response:?}");
        assert!(nodes[0].has_label("OpenCtiObject"));
        assert!(!nodes[0].has_label("Identity"));
        assert_eq!(
            nodes[0].property("opencti_raw"),
            Some(&PropertyValue::String(STANDARD.encode(raw.to_string())))
        );
    }
}
