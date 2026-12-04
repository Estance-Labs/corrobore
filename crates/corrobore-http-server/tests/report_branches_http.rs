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

//! One branch per report: a STIX import onto a branch keeps each report's
//! values for a shared STIX id apart, and a branch exports its own writes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod graph_api_support;

use std::collections::BTreeSet;

use axum::http::StatusCode;
use corrobore_engine::{
    ExportMode, ExportProfile, StixExportOptions, export_stix_bundle_from_graph,
};
use graph_api_support::{get, persistent_app, post, unique_path};
use graph_core::{NodePatch, RecordStatus, RelationshipPatch};
use graph_storage::{CanonicalEngineStore, CanonicalStoreOptions, open_storage_root};
use serde_json::{Value, json};

const AMBER: &str = "intrusion-set--c84c1d85-4ef8-5b97-855b-03fca85af6a2";
const QUIETDROP: &str = "malware--bf66c255-06f8-5a4d-b39c-d41dad91571b";
const ESTONIA: &str = "location--a13bf415-a07f-548f-ab9c-ae95e72b78d7";
const USES: &str = "relationship--2ac3c9a4-814f-5aa2-b8ed-487de7a614b8";
const TARGETS: &str = "relationship--5d0f4c8e-7a39-5b1e-9e43-3f1a2b8c6d70";
const TIME: &str = "2026-03-12T00:00:00.000Z";

fn amber(confidence: u64, description: &str) -> Value {
    json!({"type": "intrusion-set", "spec_version": "2.1", "id": AMBER, "created": TIME, "modified": TIME,
           "name": "Amber Lynx", "description": description, "confidence": confidence})
}

fn report_a() -> Value {
    json!({"type": "bundle", "id": "bundle--0a6c2b0e-0001-4000-8000-000000000001", "objects": [
        amber(80, "Report A: Amber Lynx used QuietDrop."),
        {"type": "malware", "spec_version": "2.1", "id": QUIETDROP, "created": TIME, "modified": TIME,
         "name": "QuietDrop", "is_family": true, "confidence": 75},
        {"type": "relationship", "spec_version": "2.1", "id": USES, "created": TIME, "modified": TIME,
         "relationship_type": "uses", "source_ref": AMBER, "target_ref": QUIETDROP, "confidence": 85}
    ]})
}

fn report_b() -> Value {
    json!({"type": "bundle", "id": "bundle--0a6c2b0e-0002-4000-8000-000000000002", "objects": [
        amber(30, "Report B: low confidence attribution."),
        {"type": "location", "spec_version": "2.1", "id": ESTONIA, "created": TIME, "modified": TIME,
         "name": "Estonia", "country": "EE", "x_opencti_location_type": "Country"},
        {"type": "relationship", "spec_version": "2.1", "id": TARGETS, "created": TIME, "modified": TIME,
         "relationship_type": "targets", "source_ref": AMBER, "target_ref": ESTONIA}
    ]})
}

/// The node carrying `stix_id` on `branch`, from the records API.
async fn stix_node(app: &axum::Router, branch: &str, stix_id: &str) -> Option<Value> {
    let (status, body) = get(
        app,
        &format!("/v1/graph/records?kind=node&limit=200&branch={branch}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["result"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node.to_string().contains(stix_id))
        .cloned()
}

fn description(node: &Value) -> String {
    node["properties"]["opencti.field.description"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// The report's source text as one evidence record every object refers to.
fn evidence_for(bundle: &Value, session: &str) -> Value {
    let evidence_id = format!("evidence--{}", session.trim_start_matches("session--"));
    let annotations: serde_json::Map<String, Value> = bundle["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|object| {
            (
                object["id"].as_str().unwrap().to_owned(),
                json!({"evidence_refs": [evidence_id], "confidence": 60}),
            )
        })
        .collect();
    json!({"schema_version": "1.0",
           "records": [{"id": evidence_id, "source_id": format!("document--{session}"),
                        "content_sha256": "d".repeat(64), "payload": format!("source of {session}"),
                        "locator": {"type": "page", "page": 1}}],
           "annotations": annotations})
}

async fn import(
    app: &axum::Router,
    branch: Option<&str>,
    bundle: Value,
    session: &str,
) -> (StatusCode, Value) {
    let evidence = evidence_for(&bundle, session);
    let mut request = json!({"bundle": bundle, "evidence": evidence, "session_id": session, "workspace_id": "workspace--reports"});
    if let Some(branch) = branch {
        request["branch"] = json!(branch);
    }
    post(app, "/v1/import/stix", request).await
}

fn ids(bundle: &Value) -> BTreeSet<String> {
    bundle["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|object| object["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn two_reports_on_two_branches_keep_their_own_values_and_exports() {
    let storage = unique_path("report-branches");
    let app = persistent_app(&storage);

    // main already knows Amber Lynx.
    let (status, body) = import(
        &app,
        None,
        json!({"type": "bundle", "id": "bundle--0a6c2b0e-0000-4000-8000-000000000000", "objects": [amber(50, "Shared graph.")]}),
        "session--main",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["result"].get("commit_id").is_none(), "{body}");

    for branch in ["report/a", "report/b"] {
        let (status, body) = post(&app, "/v1/graph/branches", json!({"name": branch})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, a) = import(&app, Some("report/a"), report_a(), "session--report-a").await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["result"]["applied_mutations"], 3, "{a}");
    let (status, b) = import(&app, Some("report/b"), report_b(), "session--report-b").await;
    assert_eq!(status, StatusCode::OK, "{b}");

    // Same STIX id, three values: one per branch, main untouched.
    let on = |branch: &'static str| {
        let app = app.clone();
        async move { description(&stix_node(&app, branch, AMBER).await.unwrap()) }
    };
    assert_eq!(on("report/a").await, "Report A: Amber Lynx used QuietDrop.");
    assert_eq!(
        on("report/b").await,
        "Report B: low confidence attribution."
    );
    assert_eq!(on("main").await, "Shared graph.");
    assert!(stix_node(&app, "main", QUIETDROP).await.is_none());
    assert!(stix_node(&app, "report/b", QUIETDROP).await.is_none());
    assert!(stix_node(&app, "report/a", ESTONIA).await.is_none());

    // The branch commit records the report's session and workspace.
    let commit = a["result"]["commit_id"].as_str().unwrap();
    let (status, body) = get(&app, &format!("/v1/graph/commits/{commit}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["branch"], "report/a");
    let message = body["result"]["message"].as_str().unwrap();
    assert!(
        message.contains("session--report-a") && message.contains("workspace--reports"),
        "{message}"
    );

    // Re-importing the same report changes nothing and publishes no commit.
    let (status, again) = import(&app, Some("report/a"), report_a(), "session--report-a").await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["result"]["metrics"]["duplicate"], 3, "{again}");
    assert!(again["result"].get("commit_id").is_none(), "{again}");

    // A dangling reference writes nothing on the branch.
    let dangling = json!({"type": "bundle", "id": "bundle--0a6c2b0e-0003-4000-8000-000000000003", "objects": [
        {"type": "relationship", "spec_version": "2.1", "id": "relationship--9e3f3c3a-1111-5111-8111-111111111111",
         "created": TIME, "modified": TIME, "relationship_type": "uses", "source_ref": AMBER,
         "target_ref": "malware--00000000-0000-5000-8000-000000000000"}
    ]});
    let (status, body) = import(&app, Some("report/a"), dangling, "session--report-a").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["result"]["metrics"]["unresolved_reference"], 1,
        "{body}"
    );
    assert!(body["result"].get("commit_id").is_none(), "{body}");

    // An unknown branch is refused before anything is written.
    let (status, body) = import(&app, Some("report/missing"), report_a(), "session--x").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "GRAPH_BRANCH_NOT_FOUND");

    // The export route takes the branch and scope, and fails closed without a
    // CTI provider exactly as the main export does.
    for uri in [
        "/v1/export/stix?branch=report/a&scope=branch_writes",
        "/v1/export/stix",
    ] {
        let (status, body) = get(&app, uri).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
        assert_eq!(
            body["error"]["code"], "FEATURE_NOT_AVAILABLE",
            "{uri}: {body}"
        );
    }
    let (status, body) = get(&app, "/v1/export/stix?scope=branch_writes").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "BRANCH_REQUIRED");
    let (status, body) = get(&app, "/v1/export/stix?branch=report/a&scope=everything").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "INVALID_EXPORT_SCOPE");
    drop(app);

    // What the export route builds once a CTI provider supplies findings:
    // each branch's own writes, exported on their own.
    let mut store = CanonicalEngineStore::open(
        open_storage_root(storage.clone()).unwrap(),
        CanonicalStoreOptions::default(),
    )
    .unwrap();
    let options = StixExportOptions {
        snapshot_id: "snapshot--current".to_owned(),
        transaction_id: "transaction--http-export".to_owned(),
        exporter_version: "test".to_owned(),
        profile: ExportProfile::StixMvp,
        mode: ExportMode::Permissive,
        force: true,
    };
    let mut export = |branch: &str| {
        let head = store.resolve_graph_ref(Some(branch), None).unwrap();
        let writes = store.branch_written_records(branch, Some(&head)).unwrap();
        let mut graph = store.load_commit_graph(&head, Some(&writes)).unwrap();
        // Imports land as candidates; the review that makes them exportable
        // is not part of this change, so the test stands in for it.
        for node in graph.current_node_records().unwrap() {
            graph
                .update_node(
                    node.id(),
                    NodePatch::default().set_status(RecordStatus::Exportable),
                )
                .unwrap();
        }
        for relationship in graph.current_relationship_records().unwrap() {
            graph
                .update_relationship(
                    relationship.id(),
                    RelationshipPatch::default().set_status(RecordStatus::Exportable),
                )
                .unwrap();
        }
        serde_json::to_value(export_stix_bundle_from_graph(&graph, &options, &[]).unwrap()).unwrap()
    };
    let bundle_a = export("report/a");
    let bundle_b = export("report/b");
    assert_eq!(
        ids(&bundle_a),
        BTreeSet::from([AMBER, QUIETDROP, USES].map(str::to_owned)),
        "{bundle_a}"
    );
    assert_eq!(
        ids(&bundle_b),
        BTreeSet::from([AMBER, ESTONIA, TARGETS].map(str::to_owned)),
        "{bundle_b}"
    );
    let amber_in = |bundle: &Value| {
        bundle["objects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|object| object["id"] == AMBER)
            .unwrap()["description"]
            .clone()
    };
    assert_eq!(amber_in(&bundle_a), "Report A: Amber Lynx used QuietDrop.");
    assert_eq!(amber_in(&bundle_b), "Report B: low confidence attribution.");
    drop(store);
    let _ = std::fs::remove_dir_all(storage);
}
