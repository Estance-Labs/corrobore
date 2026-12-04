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
use std::time::Duration;

use axum::{
    Json,
    extract::{Query, State},
};
use corrobore_engine::{
    EngineError, ExportMode, ExportProfile, StixExportBundle, StixExportOptions,
    export_stix_bundle_from_graph,
};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    app::AppState,
    error::ApiError,
    handlers::{
        graph_history::{map_history_error, parse_commit_id, with_store},
        stix_validate::collect_cti_export_findings,
    },
};

#[derive(Debug, Deserialize)]
pub struct ExportQuery {
    pub snapshot_id: Option<String>,
    pub transaction_id: Option<String>,
    pub exporter_version: Option<String>,
    pub mode: Option<String>,
    pub profile: Option<String>,
    pub force: Option<bool>,
    /// Export this branch's state instead of the live `main` graph.
    pub branch: Option<String>,
    /// Export the graph as it was at this commit (wins over `branch`'s head).
    pub commit: Option<String>,
    /// `graph` (default): everything visible at the branch or commit.
    /// `branch_writes`: only what the branch's own commits wrote since it
    /// was created (plus the endpoints of its relationships), so a branch
    /// per report exports that report alone.
    pub scope: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExportScope {
    Graph,
    BranchWrites,
}

pub async fn export_stix(
    State(state): State<AppState>,
    Query(query): Query<ExportQuery>,
) -> Result<Json<Value>, ApiError> {
    let options = export_options(&query)?;
    let scope = parse_scope(query.scope.as_deref())?;
    let branch = query
        .branch
        .clone()
        .filter(|branch| !branch.trim().is_empty());
    let bundle = if branch.is_some() || query.commit.is_some() || scope == ExportScope::BranchWrites
    {
        export_from_history(state, branch, query.commit.clone(), scope, options).await?
    } else {
        export_live_main(state, options).await?
    };
    let json = serde_json::to_value(bundle)
        .map_err(|error| ApiError::internal("SERIALIZATION_FAILED", error.to_string()))?;

    Ok(Json(json))
}

async fn export_live_main(
    state: AppState,
    options: StixExportOptions,
) -> Result<StixExportBundle, ApiError> {
    let timeout = Duration::from_millis(state.config.request_timeout_ms);
    let engine = state.engine.clone();
    let validation_state = state.clone();
    tokio::time::timeout(
        timeout,
        tokio::task::spawn_blocking(move || {
            let mut engine = engine
                .lock()
                .map_err(|_| ApiError::internal("STATE_LOCK_FAILED", "engine lock poisoned"))?;
            engine
                .hydrate_full_graph()
                .map_err(map_engine_export_error)?;
            let findings = collect_cti_export_findings(&validation_state, engine.graph())?;
            engine
                .export_stix_bundle_with_findings(&options, &findings)
                .map_err(map_engine_export_error)
        }),
    )
    .await
    .map_err(|_| ApiError::timeout("REQUEST_TIMEOUT", "export timeout"))?
    .map_err(|error| ApiError::internal("TASK_JOIN_FAILED", error.to_string()))?
}

/// Export a branch or a commit read from the graph history, whole or limited
/// to the branch's own writes.
async fn export_from_history(
    state: AppState,
    branch: Option<String>,
    commit: Option<String>,
    scope: ExportScope,
    options: StixExportOptions,
) -> Result<StixExportBundle, ApiError> {
    let commit = commit.as_deref().map(parse_commit_id).transpose()?;
    if scope == ExportScope::BranchWrites && branch.is_none() {
        return Err(ApiError::bad_request(
            "BRANCH_REQUIRED",
            "scope=branch_writes needs the branch whose writes to export",
        ));
    }
    let timeout = Duration::from_millis(state.config.request_timeout_ms);
    let validation_state = state.clone();
    tokio::time::timeout(
        timeout,
        with_store(&state, move |store| {
            let at = store
                .resolve_graph_ref(branch.as_deref(), commit.as_ref())
                .map_err(map_history_error)?;
            let writes = match (scope, branch.as_deref()) {
                (ExportScope::BranchWrites, Some(branch)) => Some(
                    store
                        .branch_written_records(branch, Some(&at))
                        .map_err(map_history_error)?,
                ),
                _ => None,
            };
            let graph = store
                .load_commit_graph(&at, writes.as_ref())
                .map_err(map_history_error)?;
            let findings = collect_cti_export_findings(&validation_state, &graph)?;
            export_stix_bundle_from_graph(&graph, &options, &findings)
                .map_err(map_engine_export_error)
        }),
    )
    .await
    .map_err(|_| ApiError::timeout("REQUEST_TIMEOUT", "export timeout"))?
}

fn export_options(query: &ExportQuery) -> Result<StixExportOptions, ApiError> {
    Ok(StixExportOptions {
        snapshot_id: query
            .snapshot_id
            .clone()
            .unwrap_or_else(|| "snapshot--current".to_owned()),
        transaction_id: query
            .transaction_id
            .clone()
            .unwrap_or_else(|| "transaction--http-export".to_owned()),
        exporter_version: query
            .exporter_version
            .clone()
            .unwrap_or_else(|| "corrobore-http-server-v0".to_owned()),
        profile: parse_profile(query.profile.as_deref())?,
        mode: parse_mode(query.mode.as_deref())?,
        force: query.force.unwrap_or(false),
    })
}

fn parse_scope(value: Option<&str>) -> Result<ExportScope, ApiError> {
    match value.map(|raw| raw.trim().to_ascii_lowercase()).as_deref() {
        None | Some("graph") => Ok(ExportScope::Graph),
        Some("branch_writes") => Ok(ExportScope::BranchWrites),
        Some(other) => Err(ApiError::bad_request(
            "INVALID_EXPORT_SCOPE",
            format!("unsupported export scope: {other} (graph or branch_writes)"),
        )),
    }
}

fn map_engine_export_error(error: EngineError) -> ApiError {
    match error {
        EngineError::InvalidConfiguration {
            field: "transaction_id",
            reason,
        } => ApiError::bad_request("INVALID_TRANSACTION_ID", reason),
        EngineError::InvalidConfiguration { reason, .. } => {
            ApiError::bad_request("INVALID_EXPORT_METADATA", reason)
        }
        EngineError::Export(reason) => ApiError::bad_request("EXPORT_PLAN_FAILED", reason),
        other => ApiError::internal("EXPORT_FAILED", other.to_string()),
    }
}

fn parse_mode(value: Option<&str>) -> Result<ExportMode, ApiError> {
    match value.map(|raw| raw.trim().to_ascii_lowercase()) {
        Some(mode) if mode == "strict" => Ok(ExportMode::Strict),
        Some(mode) if mode == "permissive" => Ok(ExportMode::Permissive),
        Some(mode) => Err(ApiError::bad_request(
            "INVALID_EXPORT_MODE",
            format!("unsupported export mode: {mode}"),
        )),
        None => Ok(ExportMode::Strict),
    }
}

fn parse_profile(value: Option<&str>) -> Result<ExportProfile, ApiError> {
    match value.map(|raw| raw.trim().to_ascii_lowercase()) {
        Some(profile) if profile == "stix-mvp" => Ok(ExportProfile::StixMvp),
        Some(profile) => Err(ApiError::bad_request(
            "INVALID_EXPORT_PROFILE",
            format!("unsupported export profile: {profile}"),
        )),
        None => Ok(ExportProfile::StixMvp),
    }
}
