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

//! Records imported on a report's branch become exportable on that branch
//! only through an explicit, attributed status edit that stands on retained
//! evidence; `main` and other branches keep their status.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod graph_api_support;

use std::collections::BTreeSet;

use axum::http::{Method, StatusCode};
use corrobore_engine::{
    ExportMode, ExportProfile, StixExportOptions, export_stix_bundle_from_graph,
};
use graph_api_support::{get, persistent_app, persistent_app_with, post, send_as, unique_path};
use graph_storage::{CanonicalEngineStore, CanonicalStoreOptions, open_storage_root};
use serde_json::{Value, json};

const AMBER: &str = "intrusion-set--c84c1d85-4ef8-5b97-855b-03fca85af6a2";
const QUIETDROP: &str = "malware--bf66c255-06f8-5a4d-b39c-d41dad91571b";
const ESTONIA: &str = "location--a13bf415-a07f-548f-ab9c-ae95e72b78d7";
const USES: &str = "relationship--2ac3c9a4-814f-5aa2-b8ed-487de7a614b8";
const TARGETS: &str = "relationship--5d0f4c8e-7a39-5b1e-9e43-3f1a2b8c6d70";
const TIME: &str = "2026-03-12T00:00:00.000Z";

fn object(kind: &str, id: &str, extra: Value) -> Value {
    let mut object =
        json!({"type": kind, "spec_version": "2.1", "id": id, "created": TIME, "modified": TIME});
    object
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    object
}

fn report() -> Value {
    json!({"type": "bundle", "id": "bundle--0a6c2b0e-0001-4000-8000-000000000001", "objects": [
        object("intrusion-set", AMBER, json!({"name": "Amber Lynx", "description": "Report A", "confidence": 80})),
        object("malware", QUIETDROP, json!({"name": "QuietDrop", "is_family": true, "confidence": 75})),
        object("location", ESTONIA, json!({"name": "Estonia", "country": "EE", "x_opencti_location_type": "Country"})),
        object("relationship", USES, json!({"relationship_type": "uses", "source_ref": AMBER, "target_ref": QUIETDROP, "confidence": 85})),
        object("relationship", TARGETS, json!({"relationship_type": "targets", "source_ref": AMBER, "target_ref": ESTONIA, "confidence": 60}))
    ]})
}

/// One evidence record for every object of the bundle, except `without`.
fn evidence(bundle: &Value, without: &[&str]) -> Value {
    let annotations: serde_json::Map<String, Value> = bundle["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|object| object["id"].as_str().unwrap())
        .filter(|id| !without.contains(id))
        .map(|id| {
            (
                id.to_owned(),
                json!({"evidence_refs": ["evidence--report-a-p1"], "confidence": 60}),
            )
        })
        .collect();
    json!({"schema_version": "1.0",
           "records": [{"id": "evidence--report-a-p1", "source_id": "document--report-a",
                        "content_sha256": "d".repeat(64), "payload": "Amber Lynx used QuietDrop against Estonia.",
                        "locator": {"type": "page", "page": 1}}],
           "annotations": annotations})
}

/// Records of a branch by STIX id: `(id, status)`.
async fn records(app: &axum::Router, branch: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for kind in ["node", "relationship"] {
        let (status, body) = get(
            app,
            &format!("/v1/graph/records?kind={kind}&limit=200&branch={branch}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let key = if kind == "node" {
            "nodes"
        } else {
            "relationships"
        };
        for record in body["result"][key].as_array().unwrap() {
            if let Some(stix) = record["properties"]["opencti.canonical_id"].as_str() {
                out.push((
                    stix.to_owned(),
                    record["id"].as_str().unwrap().to_owned(),
                    record["status"].as_str().unwrap_or_default().to_owned(),
                ));
            }
        }
    }
    out
}

fn graph_id(records: &[(String, String, String)], stix: &str) -> String {
    records
        .iter()
        .find(|(id, _, _)| id == stix)
        .unwrap_or_else(|| panic!("{stix} not in {records:?}"))
        .1
        .clone()
}

fn status_of(records: &[(String, String, String)], stix: &str) -> String {
    records
        .iter()
        .find(|(id, _, _)| id == stix)
        .map(|(_, _, status)| status.clone())
        .unwrap_or_default()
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
async fn reviewed_records_become_exportable_on_their_branch_only() {
    let storage = unique_path("branch-review");
    let app = persistent_app(&storage);

    // main and a second report branch hold Amber Lynx as a candidate.
    let base = json!({"type": "bundle", "id": "bundle--0a6c2b0e-0000-4000-8000-000000000000",
                      "objects": [object("intrusion-set", AMBER, json!({"name": "Amber Lynx", "description": "Shared", "confidence": 50}))]});
    let (status, body) = post(&app, "/v1/import/stix", json!({"bundle": base})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for branch in ["report/a", "report/b"] {
        let (status, body) = post(&app, "/v1/graph/branches", json!({"name": branch})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    // Estonia is imported without evidence.
    let bundle = report();
    let (status, body) = post(
        &app,
        "/v1/import/stix",
        json!({"bundle": bundle, "evidence": evidence(&bundle, &[ESTONIA]), "branch": "report/a",
               "session_id": "session--report-a"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let on_a = records(&app, "report/a").await;
    assert!(
        on_a.iter().all(|(_, _, status)| status == "candidate"),
        "imports never land exportable: {on_a:?}"
    );
    let node = |stix: &str| graph_id(&on_a, stix);

    // No reason: refused.
    let promote = |edits: Value, message: Option<&str>| {
        let mut body = json!({"branch": "report/a", "actor": "actor--analyst", "edits": edits});
        if let Some(message) = message {
            body["message"] = json!(message);
        }
        body
    };
    let (status, body) = post(
        &app,
        "/v1/graph/edits",
        promote(
            json!([{"op": "set_status", "node_id": node(AMBER), "status": "exportable"}]),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("reason"),
        "{body}"
    );

    // No evidence: refused, nothing written.
    let (status, body) = post(
        &app,
        "/v1/graph/edits",
        promote(
            json!([{"op": "set_status", "node_id": node(ESTONIA), "status": "exportable"}]),
            Some("evidence reviewed"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("evidence"),
        "{body}"
    );

    // Tombstoned is a deletion, not a status edit.
    let (status, body) = post(
        &app,
        "/v1/graph/edits",
        promote(
            json!([{"op": "set_status", "node_id": node(AMBER), "status": "tombstoned"}]),
            Some("evidence reviewed"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // The reviewed promotion: Amber Lynx, QuietDrop, `uses`, and `targets`
    // whose endpoint Estonia stays a candidate.
    let (status, body) = post(
        &app,
        "/v1/graph/edits",
        promote(
            json!([
                {"op": "set_status", "node_id": node(AMBER), "status": "exportable"},
                {"op": "set_status", "node_id": node(QUIETDROP), "status": "exportable"},
                {"op": "set_relationship_status", "relationship_id": node(USES), "status": "exportable"},
                {"op": "set_relationship_status", "relationship_id": node(TARGETS), "status": "exportable"}
            ]),
            Some("evidence reviewed: report A page 1 states each object"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["branch"], "report/a");
    let commit = body["result"]["commit_id"].as_str().unwrap().to_owned();
    let (_, detail) = get(&app, &format!("/v1/graph/commits/{commit}")).await;
    assert_eq!(detail["result"]["actor"], "actor--analyst", "{detail}");
    assert_eq!(
        detail["result"]["message"],
        "evidence reviewed: report A page 1 states each object"
    );

    let on_a = records(&app, "report/a").await;
    for stix in [AMBER, QUIETDROP, USES, TARGETS] {
        assert_eq!(status_of(&on_a, stix), "exportable", "{stix}: {on_a:?}");
    }
    assert_eq!(status_of(&on_a, ESTONIA), "candidate");
    assert_eq!(status_of(&records(&app, "main").await, AMBER), "candidate");
    assert_eq!(
        status_of(&records(&app, "report/b").await, AMBER),
        "candidate"
    );
    drop(app);

    // The branch export (what the route builds once a CTI provider supplies
    // findings): the reviewed records, not the relationship whose endpoint
    // is not exportable.
    let mut store = CanonicalEngineStore::open(
        open_storage_root(storage.clone()).unwrap(),
        CanonicalStoreOptions::default(),
    )
    .unwrap();
    let mut export = |branch: &str, mode: ExportMode| {
        let head = store.resolve_graph_ref(Some(branch), None).unwrap();
        let writes = store.branch_written_records(branch, Some(&head)).unwrap();
        let graph = store.load_commit_graph(&head, Some(&writes)).unwrap();
        let options = StixExportOptions {
            snapshot_id: "snapshot--current".to_owned(),
            transaction_id: "transaction--http-export".to_owned(),
            exporter_version: "test".to_owned(),
            profile: ExportProfile::StixMvp,
            mode,
            force: false,
        };
        export_stix_bundle_from_graph(&graph, &options, &[])
            .map(|bundle| serde_json::to_value(bundle).unwrap())
            .map_err(|error| error.to_string())
    };
    let bundle = export("report/a", ExportMode::Permissive).unwrap();
    assert_eq!(
        ids(&bundle),
        BTreeSet::from([AMBER, QUIETDROP, USES].map(str::to_owned)),
        "{bundle}"
    );
    let exclusions = bundle["export_diagnostics"]["exclusions"].to_string();
    assert!(exclusions.contains("CTI_ENDPOINT_EXCLUDED"), "{exclusions}");
    let strict = export("report/a", ExportMode::Strict).unwrap_err();
    // Strict mode refuses the plan instead of dropping the relationship.
    assert!(strict.contains("CTI_ENDPOINT_EXCLUDED"), "{strict}");
    let main_head = store.resolve_graph_ref(None, None).unwrap();
    let main = store.load_commit_graph(&main_head, None).unwrap();
    assert!(
        main.current_node_records()
            .unwrap()
            .iter()
            .all(|node| node.status() == graph_core::RecordStatus::Candidate)
    );
    drop(store);
    let _ = std::fs::remove_dir_all(storage);
}

const EDITOR: &str = "editor-secret-token-0001";
const ANALYST: &str = "analyst-secret-token-002";

#[tokio::test]
async fn a_status_edit_needs_the_review_action_on_the_branch() {
    let policy = unique_path("review-policy").with_extension("yaml");
    std::fs::write(
        &policy,
        r#"
version: 1
groups:
  writers: [act-editor, act-analyst]
protected_branches: [main]
rules:
  - id: everyone-reads
    allow: { actors: any, actions: [read], branch_scope: any }
  - id: writers-change-drafts
    allow: { actors: { group: writers }, actions: [change], branch_scope: unprotected }
  - id: writers-open-drafts
    allow: { actors: { group: writers }, actions: [branch_create], target_branch_scope: unprotected }
  - id: analyst-reviews-drafts
    allow: { actors: { ids: [act-analyst] }, actions: [review], branch_scope: unprotected }
"#,
    )
    .unwrap();
    let tokens = json!({"act-editor": EDITOR, "act-analyst": ANALYST}).to_string();
    let policy = policy.display().to_string();
    let app = persistent_app_with(
        &unique_path("review-policy-store"),
        &[
            ("CORROBORE_HTTP_POLICY_FILE", policy.as_str()),
            ("CORROBORE_HTTP_BEARER_TOKENS_JSON", tokens.as_str()),
        ],
    );
    let call = |token: &'static str, method: Method, uri: &'static str, body: Option<Value>| {
        let app = app.clone();
        async move { send_as(&app, token, method, uri, body, &[]).await }
    };
    let (status, body) = call(
        EDITOR,
        Method::POST,
        "/v1/graph/branches",
        Some(json!({"name": "report/a"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bundle = report();
    let (status, body) = call(
        EDITOR,
        Method::POST,
        "/v1/import/stix",
        Some(json!({"bundle": bundle, "evidence": evidence(&bundle, &[]), "branch": "report/a"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        EDITOR,
        Method::GET,
        "/v1/graph/records?kind=node&limit=200&branch=report/a",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let amber = body["result"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["properties"]["opencti.canonical_id"] == AMBER)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let edit = json!({"branch": "report/a", "message": "evidence reviewed",
                      "edits": [{"op": "set_status", "node_id": amber, "status": "exportable"}]});

    let (status, body) = call(EDITOR, Method::POST, "/v1/graph/edits", Some(edit.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "POLICY_DENIED", "{body}");
    let (status, body) = call(ANALYST, Method::POST, "/v1/graph/edits", Some(edit)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let commit = body["result"]["commit_id"].as_str().unwrap().to_owned();
    let (_, detail) = send_as(
        &app,
        ANALYST,
        Method::GET,
        &format!("/v1/graph/commits/{commit}"),
        None,
        &[],
    )
    .await;
    assert_eq!(detail["result"]["actor"], "act-analyst", "{detail}");
}
