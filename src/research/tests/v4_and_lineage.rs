//! Gateway tests for `research.v4` matrix/GPU study plans, cross-sectional factor screener,
//! `ObjectRef` catalog and forward/reverse lineage, lightweight library summary,
//! and read-only Colab/24h node compute capacity.

use super::*;
use crate::research::{
    FACTOR_SCREENER,
    library::{PATH as LIBRARY_PATH, SUMMARY_PATH as LIBRARY_SUMMARY_PATH},
    lineage::{RESEARCH_CAPACITY, RESEARCH_CATALOG, RESEARCH_LINEAGE},
};

fn canonical_json_recursive(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => out.push_str(&serde_json::to_string(s).unwrap()),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical_json_recursive(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap());
                out.push(':');
                canonical_json_recursive(v, out);
            }
            out.push('}');
        }
    }
}

fn canonical_str(v: &Value) -> String {
    let mut out = String::new();
    canonical_json_recursive(v, &mut out);
    out
}

fn obj_ref(kind: &str, id: &str, version: &str, hex_char: char) -> Value {
    json!({
        "kind": kind,
        "id": id,
        "version": version,
        "digest": format!("sha256:{}", hex_char.to_string().repeat(64))
    })
}

fn sample_v4_spec(task_type: &str) -> Value {
    let dataset_ref = obj_ref("dataset_bars", "synthetic/equities_1d", "1.0.0", '1');
    let factor_a = obj_ref("factor_panel", "synthetic/mom_20d", "1.0.0", '2');
    let factor_b = obj_ref("factor_panel", "synthetic/rev_5d", "1.0.0", '3');
    let corr_ref = obj_ref("factor_corr_matrix", "synthetic/corr_q4", "1.0.0", '4');

    let (dataset_refs, factor_refs, corr_refs, layout, block_shape, arch, weights_fmt) =
        match task_type {
            "factor_mining" => (
                json!([dataset_ref]),
                json!([]),
                json!([]),
                "panel_chunked",
                json!([64, 32]),
                Value::Null,
                Value::Null,
            ),
            "factor_correlation" => (
                json!([]),
                json!([factor_a, factor_b]),
                json!([]),
                "symmetric_tiles",
                json!([8, 8]),
                Value::Null,
                Value::Null,
            ),
            "deep_learning_factor" => (
                json!([dataset_ref]),
                json!([factor_a]),
                json!([]),
                "time_major",
                json!([64, 16]),
                json!("tcn_sequence_v1"),
                json!("safetensors"),
            ),
            "factor_combination_search" => (
                json!([dataset_ref]),
                json!([factor_a, factor_b]),
                json!([corr_ref]),
                "asset_major",
                json!([32, 16]),
                Value::Null,
                Value::Null,
            ),
            _ => unreachable!(),
        };

    json!({
        "schema": "research.v4",
        "task_type": task_type,
        "request_id": format!("req_{task_type}"),
        "research_id": format!("v4-{}", task_type.replace('_', "-")),
        "version": 1,
        "as_of_ns": "1764374400000000000",
        "execution_venue": "hosted_colab",
        "universe_ref": obj_ref("dataset_bars", "synthetic/us_core", "1.0.0", 'a'),
        "dataset_refs": dataset_refs,
        "factor_refs": factor_refs,
        "corr_matrix_refs": corr_refs,
        "model_refs": [],
        "windows": {
            "train": {
                "start_ns": "1704067200000000000",
                "end_ns": "1735689600000000000",
                "bars": 120
            },
            "validation": {
                "start_ns": "1736294400000000000",
                "end_ns": "1751328000000000000",
                "bars": 60
            },
            "bar_interval_ns": "86400000000000",
            "label_horizon_bars": 5,
            "purge_bars": 5,
            "embargo_bars": 2
        },
        "cost_model": {
            "commission_bps": "1.5000",
            "slippage_bps": "3.5000",
            "borrow_bps_annual": "25.0000",
            "min_trade_notional": "1000.00"
        },
        "search_space": {
            "method": "bayes",
            "seed": 42,
            "trials": 4,
            "batch_size": 2,
            "param_grid": {
                "lookback": ["10", "20"],
                "l2_penalty": ["0.01", "0.10"]
            },
            "architecture_id": arch,
            "weights_format": weights_fmt
        },
        "constraints": {
            "long_only": false,
            "max_turnover": "1.5000",
            "max_pairwise_corr": "0.7000",
            "min_single_weight": "-0.1000",
            "max_single_weight": "0.1000",
            "min_coverage_ratio": "0.8500"
        },
        "objective": {
            "primary_metric": "rank_ic",
            "direction": "maximize",
            "min_accept_threshold": "0.0200",
            "weights": {"rank_ic": "1.0000"}
        },
        "budget": {
            "max_wall_seconds": 1800,
            "max_compute_units": "25.0000",
            "max_attempts": 32,
            "priority": 4,
            "expires_at": 4102444800_i64
        },
        "matrix_mode": {
            "layout": layout,
            "tensor_shape": [256, 64, 16],
            "block_shape": block_shape,
            "max_parallel_shards": 4,
            "compute_dtype": "float32",
            "verification_policy": {
                "mode": "seeded_cpu_spotcheck",
                "abs_tol": "0.0001",
                "rel_tol": "0.0010",
                "spotcheck_fraction": "0.1000",
                "deterministic_seed": 7
            }
        },
        "compute": "prefer_gpu",
        "cpu_fallback": true,
        "gpu_policy": {
            "estimated_vram_mb": 8192,
            "preferred_tiers": ["L4", "A100"],
            "allow_chunk_downsize": true,
            "min_block_shape": [8, 8]
        }
    })
}

fn build_v4_preview(spec: &Value) -> Value {
    let raw = canonical_str(spec);
    let digest = format!("{:x}", Sha256::digest(raw.as_bytes()));
    json!({
        "research_id": spec["research_id"],
        "version": spec["version"],
        "digest": digest,
        "canonical": raw,
        "max_attempts": spec["budget"]["max_attempts"],
        "rounds": 2,
        "schema_version": "research.v4",
        "task_type": spec["task_type"],
        "request_id": spec["request_id"],
        "lifecycle_stage": "draft"
    })
}

fn build_v4_completed_entry(spec: &Value) -> Value {
    let mut plan = build_v4_preview(spec);
    plan["lifecycle_stage"] = json!("registered");
    let digest = plan["digest"].as_str().unwrap().to_owned();
    let matrix_finding = json!({
        "schema": "research-v4-result.v1",
        "task_type": spec["task_type"],
        "request_digest": digest,
        "completed_shards": 4,
        "total_shards": 4,
        "verification_mode": "seeded_cpu_spotcheck",
        "verification_passed": true,
        "max_abs_error": "0.000012",
        "max_rel_error": "0.000250",
        "allocated_tier": "L4",
        "estimated_vram_mb": 8192,
        "peak_vram_mb": 6144,
        "compute_units_charged": "4.2500",
        "wall_seconds": 310,
        "degradation_reason": "none",
        "execution_verification": "hardware_verified",
        "primary_metric_name": "rank_ic",
        "primary_metric_value": "0.0482500000000001",
        "rank_ic": "0.0482500000000001",
        "net_return": "0.14200000",
        "turnover": "0.38000000",
        "emitted_refs": [obj_ref("factor_panel", "synthetic/out_panel", "1.0.0", '9')]
    });
    let progress = json!({
        "revision": 0,
        "synced_at": 1764374400,
        "status": "complete",
        "reason": "none",
        "accepted": [1, 2, 3, 4],
        "pending": [],
        "attempts": 5,
        "failures": 0,
        "duplicates": 1,
        "conflicts": 0,
        "sessions": [{
            "session": "a1b2c3d4e5f6",
            "capability": "gpu",
            "availability": "ready",
            "attempts": 5,
            "accepted": 4
        }],
        "permission": "generated",
        "report": "e".repeat(64),
        "verdict": "simulation",
        "resource_trend": "stable",
        "coverage": "ready",
        "paper": "unknown",
        "matrix_finding": matrix_finding
    });
    json!({
        "plan": plan,
        "revision": 0,
        "state": "active",
        "lifecycle_stage": "verified_complete",
        "priority": spec["budget"]["priority"],
        "attempt_limit": spec["budget"]["max_attempts"],
        "actions": [],
        "progress": progress
    })
}

#[tokio::test]
async fn research_v4_plans_preserve_verbatim_content_support_all_task_types_and_fail_closed() {
    for task_type in [
        "factor_mining",
        "factor_correlation",
        "deep_learning_factor",
        "factor_combination_search",
    ] {
        let canonical_spec = sample_v4_spec(task_type);
        let mut wire_spec = canonical_spec.clone();
        // Send URI shorthand in the raw content to verify verbatim transport + URI canonicalization!
        wire_spec["universe_ref"] = json!(format!(
            "fertile://dataset_bars/synthetic/us_core@1.0.0#sha256:{}",
            "a".repeat(64)
        ));
        let verbatim_content = format!(
            "\n  {}\n",
            serde_json::to_string_pretty(&wire_spec).unwrap()
        );
        let expected_preview = build_v4_preview(&canonical_spec);
        let expected_entry = build_v4_completed_entry(&canonical_spec);

        let lowered_entry = {
            let mut e = expected_entry.clone();
            e.as_object_mut().unwrap().remove("progress");
            e["revision"] = json!(1);
            e["attempt_limit"] = json!(20);
            e["lifecycle_stage"] = json!("registered");
            e["actions"] = json!([{
                "revision": 1,
                "action": "lower_budget",
                "value": 20,
                "created": 1764374500
            }]);
            e
        };

        let expected_verbatim = verbatim_content.clone();
        let preview_resp = expected_preview.clone();
        let register_resp = expected_entry.clone();
        let list_resp = expected_entry.clone();
        let control_resp = lowered_entry.clone();

        let stub = Router::new()
            .route(
                STUDY_PREVIEW,
                post(move |h: HeaderMap, Json(v): Json<Value>| {
                    let expected_verbatim = expected_verbatim.clone();
                    let preview_resp = preview_resp.clone();
                    async move {
                        assert_finance_headers(&h);
                        assert_eq!(v["content"].as_str().unwrap(), expected_verbatim);
                        Json(preview_resp)
                    }
                }),
            )
            .route(
                STUDIES,
                get(move |h: HeaderMap| {
                    let list_resp = list_resp.clone();
                    async move {
                        assert_finance_headers(&h);
                        Json(json!({"items": [list_resp]}))
                    }
                })
                .post({
                    let expected_verbatim = verbatim_content.clone();
                    move |h: HeaderMap, Json(v): Json<Value>| {
                        let expected_verbatim = expected_verbatim.clone();
                        let register_resp = register_resp.clone();
                        async move {
                            assert_finance_headers(&h);
                            assert_eq!(v["content"].as_str().unwrap(), expected_verbatim);
                            Json(register_resp)
                        }
                    }
                }),
            )
            .route(
                STUDY_CONTROL,
                post(move |h: HeaderMap, Json(v): Json<Value>| {
                    let control_resp = control_resp.clone();
                    async move {
                        assert_finance_headers(&h);
                        assert_eq!(v["action"], "lower_budget");
                        assert_eq!(v["value"], 20);
                        Json(control_resp)
                    }
                }),
            );

        let web = Gateway::new(stub).await;
        let doc = json!({"content": verbatim_content});
        assert_eq!(
            web.json(
                web.admin(Request::post(STUDY_PREVIEW)),
                doc.clone(),
                StatusCode::OK
            )
            .await,
            expected_preview
        );
        assert_eq!(
            web.json(web.admin(Request::post(STUDIES)), doc, StatusCode::OK)
                .await,
            expected_entry
        );
        assert_eq!(web.get(STUDIES).await, json!({"items": [expected_entry]}));
        // Verify lower_budget with value = 20 (> 17, valid for v4 max_attempts = 32)!
        let ctrl = json!({
            "digest": expected_preview["digest"],
            "expected_revision": 0,
            "action": "lower_budget",
            "value": 20
        });
        assert_eq!(
            web.json(
                web.admin(Request::post(STUDY_CONTROL)),
                ctrl,
                StatusCode::OK
            )
            .await,
            lowered_entry
        );
    }

    // Large (>16 KiB, <=64 KiB) research.v4 document passes body limit cleanly.
    let mut big_v4 = sample_v4_spec("factor_mining");
    let padded_grid: Vec<String> = (1..=60)
        .map(|i| format!("window_cfg_{i:02}_{}", "x".repeat(60)))
        .collect();
    for g in 0..5 {
        big_v4["search_space"]["param_grid"][format!("grid_axis_{g}")] = json!(padded_grid);
    }
    let big_raw = serde_json::to_string_pretty(&big_v4).unwrap();
    assert!(big_raw.len() > 18_000 && big_raw.len() < 60_000);
    let big_preview = build_v4_preview(&big_v4);
    let expected_big_preview = big_preview.clone();
    let web_big = Gateway::new(Router::new().route(
        STUDY_PREVIEW,
        post(move || {
            let p = big_preview.clone();
            async move { Json(p) }
        }),
    ))
    .await;
    assert_eq!(
        web_big
            .json(
                web_big.admin(Request::post(STUDY_PREVIEW)),
                json!({"content": big_raw}),
                StatusCode::OK,
            )
            .await,
        expected_big_preview
    );

    // Fail-closed receipt tampering on research.v4 MatrixFinding -> 502!
    let base_entry = build_v4_completed_entry(&sample_v4_spec("factor_mining"));
    for (ptr, bad_val) in [
        ("/progress/matrix_finding/completed_shards", json!(3)),
        ("/progress/matrix_finding/max_abs_error", json!("0.0500")),
        ("/progress/matrix_finding/allocated_tier", json!("H200")),
        ("/progress/matrix_finding/peak_vram_mb", json!(0)),
        ("/progress/matrix_finding/rank_ic", json!("1.25")),
        (
            "/progress/matrix_finding/primary_metric_value",
            json!("4.8e-2"),
        ),
        (
            "/progress/matrix_finding/emitted_refs/0/version",
            json!("latest"),
        ),
        ("/progress/verdict", json!("candidate_verified")),
    ] {
        let mut tampered = base_entry.clone();
        *tampered.pointer_mut(ptr).unwrap() = bad_val;
        let web_bad = Gateway::new(Router::new().route(
            STUDIES,
            get(move || {
                let tampered = tampered.clone();
                async move { Json(json!({"items": [tampered]})) }
            }),
        ))
        .await;
        web_bad
            .json(
                web_bad.admin(Request::get(STUDIES)),
                Value::Null,
                StatusCode::BAD_GATEWAY,
            )
            .await;
    }

    // Fail-closed registration before upstream on float numbers, 'latest', label leakage, or .pkl!
    let web_reject = Gateway::new(Router::new()).await;
    let mut leaked_window = sample_v4_spec("factor_mining");
    leaked_window["windows"]["purge_bars"] = json!(2); // < label_horizon_bars (5)!
    let mut mutable_ver = sample_v4_spec("factor_mining");
    mutable_ver["universe_ref"]["version"] = json!("latest");
    let mut unsafe_pkl = sample_v4_spec("factor_mining");
    unsafe_pkl["search_space"]["param_grid"]["checkpoint"] = json!(["model.pkl"]);
    let float_raw = canonical_str(&sample_v4_spec("factor_mining"))
        .replace(r#""commission_bps":"1.5000""#, r#""commission_bps":1.5"#);

    for bad_content in [
        leaked_window.to_string(),
        mutable_ver.to_string(),
        unsafe_pkl.to_string(),
        float_raw,
    ] {
        web_reject
            .json(
                web_reject.admin(Request::post(STUDIES)),
                json!({"content": bad_content}),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await;
    }
}

fn sample_license() -> Value {
    json!({
        "license_id": "synthetic.research",
        "derive_allowed": true,
        "display_allowed": true,
        "cross_device": true,
        "hosted_colab": true,
        "revoked": false,
        "expires_at_ns": 4102444800000000000_i64
    })
}

fn sample_screener_response() -> Value {
    json!({
        "schema_version": 1,
        "as_of": "2025-11-28T22:00:00Z",
        "freshness": "fresh",
        "next_cursor": null,
        "items": [{
            "rank": 1,
            "object_ref": obj_ref("factor_definition", "alpha/mom_20d", "1.0.0", '5'),
            "title": "20-Day Cross-Sectional Momentum",
            "review_state": "candidate",
            "tradable": false,
            "study_digest": "6".repeat(64),
            "rank_ic": "0.05120000",
            "icir": "0.84200000",
            "net_return": "0.16450000",
            "gross_return": "0.18900000",
            "turnover": "0.31200000",
            "max_pairwise_corr": "0.42000000",
            "coverage_ratio": "0.98500000",
            "dataset_window": {
                "as_of": "2025-11-28T21:00:00Z",
                "bar_frequency": "1d",
                "start": "2024-01-02",
                "end": "2025-11-28",
                "dataset_ref": obj_ref("dataset_bars", "bars/us_daily", "1.0.0", '1')
            },
            "applicability_bounds": {
                "asset_scope": ["us_equity"],
                "horizon_bars": 5,
                "universe_id": "us_liquid_core",
                "min_liquidity_notional": "5000000.00",
                "max_capacity_notional": "50000000.00"
            },
            "access": sample_license(),
            "universes": [{
                "id": "us_liquid_core",
                "label": "US Liquid Core",
                "traded_value_currency": "USD",
                "rows": [
                    {
                        "freshness": "fresh",
                        "instrument": "MSFT",
                        "rank": 1,
                        "value": "1.84200000",
                        "percentile": "98.5000",
                        "return_5d_percent": "2.1500",
                        "return_20d_percent": "6.4000",
                        "traded_value": "9850000000.00"
                    }
                ]
            }]
        }]
    })
}

fn sample_catalog_item(kind: &str, id: &str, ver: &str, hex_char: char) -> Value {
    let digest = format!("sha256:{}", hex_char.to_string().repeat(64));
    let category = match kind {
        "dataset_bars" => "bars",
        "factor_definition" => "factors",
        "strategy_template" => "strategies",
        _ => "studies",
    };
    json!({
        "envelope": {
            "schema_version": "object-ref.v1",
            "object_ref": {
                "kind": kind,
                "id": id,
                "version": ver,
                "digest": digest
            },
            "category": category,
            "canonical_uri": format!("fertile://{kind}/{id}@{ver}#{digest}"),
            "source": "synthetic.catalog",
            "created_at_ns": 1764374400000000000_i64,
            "as_of_ns": 1764370000000000000_i64,
            "window_start_ns": 1704067200000000000_i64,
            "window_end_ns": 1764370000000000000_i64,
            "quality_status": "verified",
            "review_state": "out_of_sample_validation",
            "license": sample_license(),
            "visibility_partition": "dev",
            "instruments": ["SPY", "MSFT"],
            "topics": ["momentum"],
            "storage_relpath": format!("objects/{kind}/{ver}/payload.json")
        },
        "dependencies": [obj_ref("dataset_bars", "bars/us_daily", "1.0.0", '1')],
        "outputs": [],
        "consumers": [obj_ref("strategy_template", "strat/mom_core", "1.0.0", '7')],
        "legacy_aliases": ["alpha.mom_20d@1.0.0"],
        "metadata": {
            "title": "20-Day Momentum Factor",
            "hypothesis": "Intermediate horizon trend continuation post liquidity filter",
            "formula_dag_summary": {
                "expression": "rank(close / delay(close, 20) - 1)",
                "operators": ["delay", "div", "sub", "rank"],
                "lookback_bars": 20,
                "node_count": 6
            },
            "parameters": {"lookback": "20"},
            "source_reference": {
                "source_kind": "library_card",
                "source_ref": "cards/mom-card@2",
                "section": "sections:1-3"
            },
            "sample_interval": {
                "start_ns": 1704067200000000000_i64,
                "end_ns": 1764370000000000000_i64,
                "frequency": "1d",
                "bar_count": 250,
                "calendar": "XNYS"
            },
            "data_gaps": [{
                "gap_class": "settled_sparse",
                "count": 2,
                "affected_instruments": ["MSFT"]
            }],
            "applicability_limits": ["US liquid equities >= $5M ADV"],
            "correlation_blocks": {
                "factor_count": 4,
                "method": "spearman_rank",
                "populated_tiles": 4,
                "tile_size": 2,
                "max_abs_corr": "0.42000000",
                "mean_abs_corr": "0.18000000"
            },
            "combination_weights": {
                "alpha/mom_20d@1.0.0": "0.65000000",
                "alpha/rev_5d@1.0.0": "0.35000000"
            },
            "validation_and_holdout": {
                "validation_passed": true,
                "verification_mode": "seeded_cpu_spotcheck",
                "primary_metric": "rank_ic",
                "validation_score": "0.05120000",
                "multiple_testing_deflated_score": "0.04100000",
                "holdout_revealed": false,
                "holdout_reveal_count": 0
            }
        }
    })
}

fn sample_lineage_response() -> Value {
    let root = sample_catalog_item("factor_definition", "alpha/mom_20d", "1.0.0", '5');
    let dep = sample_catalog_item("dataset_bars", "bars/us_daily", "1.0.0", '1');
    let consumer = sample_catalog_item("strategy_template", "strat/mom_core", "1.0.0", '7');
    json!({
        "schema_version": "lineage-index.v1",
        "lineage_digest": format!("sha256:{}", "8".repeat(64)),
        "root": root,
        "forward_dependencies": [{
            "object_ref": dep["envelope"]["object_ref"],
            "relation": "depends_on",
            "distance": 1,
            "tainted_license": false,
            "envelope": dep["envelope"]
        }],
        "reverse_consumers": [{
            "object_ref": consumer["envelope"]["object_ref"],
            "relation": "consumed_by",
            "distance": 1,
            "tainted_license": false,
            "envelope": consumer["envelope"]
        }],
        "edges": [
            {
                "edge_type": "depends_on",
                "from": obj_ref("factor_definition", "alpha/mom_20d", "1.0.0", '5'),
                "to": obj_ref("dataset_bars", "bars/us_daily", "1.0.0", '1')
            },
            {
                "edge_type": "depends_on",
                "from": obj_ref("strategy_template", "strat/mom_core", "1.0.0", '7'),
                "to": obj_ref("factor_definition", "alpha/mom_20d", "1.0.0", '5')
            }
        ],
        "total_edges": 2,
        "integrity": {
            "dangling_refs_count": 0,
            "has_cycles": false,
            "holdout_leak_detected": false,
            "license_tainted": false
        }
    })
}

fn sample_capacity_response() -> Value {
    json!({
        "state": "current",
        "observed_at": "2025-11-28T22:10:00Z",
        "dispatcher": {
            "status": "running",
            "active_colab_sessions": 1,
            "max_colab_sessions": 4,
            "remaining_daily_cu": "87.5000",
            "low_cu_alert": false,
            "available_tiers": ["T4", "L4", "A100"],
            "last_orphan_reap_at": "2025-11-28T22:05:00Z",
            "reaped_orphans": 2,
            "online_research_nodes": 1
        },
        "nodes": [{
            "node_id": "research-node-01",
            "state": "ready_idle",
            "gpu_tier": "L4",
            "gpu_model": "NVIDIA L4",
            "vram_mb": 24576,
            "free_vram_mb": 20480,
            "cuda_version": "12.4",
            "verification_mode": "hardware_verified",
            "verified_at": "2025-11-28T22:09:30Z",
            "expires_at": "2025-11-28T22:25:00Z"
        }]
    })
}

#[tokio::test]
async fn screener_catalog_lineage_and_capacity_enforce_auth_exact_decimals_and_pinned_refs() {
    let catalog_page = json!({
        "schema_version": "object-catalog.v1",
        "active_release_id": "rel-20251128-01",
        "manifest_digest": format!("sha256:{}", "a".repeat(64)),
        "lineage_digest": format!("sha256:{}", "8".repeat(64)),
        "total": 1,
        "next_cursor": null,
        "items": [sample_catalog_item("factor_definition", "alpha/mom_20d", "1.0.0", '5')]
    });
    let expected_screener = sample_screener_response();
    let expected_catalog = catalog_page.clone();
    let expected_lineage = sample_lineage_response();
    let expected_capacity = sample_capacity_response();

    let stub = Router::new()
        .route(
            FACTOR_SCREENER,
            get({
                let s = expected_screener.clone();
                move |h: HeaderMap| {
                    let s = s.clone();
                    async move {
                        assert_finance_headers(&h);
                        Json(s)
                    }
                }
            }),
        )
        .route(
            RESEARCH_CATALOG,
            get({
                let c = expected_catalog.clone();
                move |h: HeaderMap| {
                    let c = c.clone();
                    async move {
                        assert_finance_headers(&h);
                        Json(c)
                    }
                }
            }),
        )
        .route(
            RESEARCH_LINEAGE,
            get({
                let l = expected_lineage.clone();
                move |h: HeaderMap| {
                    let l = l.clone();
                    async move {
                        assert_finance_headers(&h);
                        Json(l)
                    }
                }
            }),
        )
        .route(
            RESEARCH_CAPACITY,
            get({
                let cap = expected_capacity.clone();
                move |h: HeaderMap| {
                    let cap = cap.clone();
                    async move {
                        assert_finance_headers(&h);
                        Json(cap)
                    }
                }
            }),
        );

    let web = Gateway::new(stub).await;

    // 1. Auth & cross-origin protection on all new GET/HEAD routes.
    for path in [
        FACTOR_SCREENER,
        RESEARCH_CATALOG,
        RESEARCH_LINEAGE,
        RESEARCH_CAPACITY,
        LIBRARY_SUMMARY_PATH,
    ] {
        for method in [Method::GET, Method::HEAD] {
            let resp = web
                .send(Request::builder().method(method).uri(path), Body::empty())
                .await;
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{path}");
            assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
        }
    }

    // 2. Successful admin reads preserve exact decimals and lineage structure verbatim.
    assert_eq!(
        web.get(&format!(
            "{FACTOR_SCREENER}?factor_id=alpha/mom_20d&version=1.0.0&universe=us_liquid_core"
        ))
        .await,
        expected_screener
    );
    assert_eq!(
        web.get(&format!(
            "{RESEARCH_CATALOG}?kind=factor_definition&category=factors&visibility_partition=dev"
        ))
        .await,
        expected_catalog
    );
    assert_eq!(
        web.get(&format!(
            "{RESEARCH_LINEAGE}?kind=factor_definition&id=alpha/mom_20d&version=1.0.0&transitive=true"
        ))
        .await,
        expected_lineage
    );
    assert_eq!(web.get(RESEARCH_CAPACITY).await, expected_capacity);

    // 3. Mutable version aliases ('latest') are rejected with 400 mutable_version_forbidden!
    for mutable_url in [
        format!("{FACTOR_SCREENER}?version=latest"),
        format!("{RESEARCH_LINEAGE}?kind=factor_definition&id=alpha/mom_20d&version=latest"),
    ] {
        let err = web
            .json(
                web.admin(Request::get(&mutable_url)),
                Value::Null,
                StatusCode::BAD_REQUEST,
            )
            .await;
        assert_eq!(err["error"]["code"], "mutable_version_forbidden");
    }

    // Capacity rejects query parameters with 400.
    assert_eq!(
        web.json(
            web.admin(Request::get(format!("{RESEARCH_CAPACITY}?node=1"))),
            Value::Null,
            StatusCode::BAD_REQUEST,
        )
        .await["error"]["code"],
        "invalid_research_capacity_query"
    );

    // 4. Tampered upstream responses fail closed with 502!
    let mut bad_screener = sample_screener_response();
    bad_screener["items"][0]["tradable"] = json!(true);

    let mut bad_catalog = catalog_page.clone();
    bad_catalog["items"][0]["envelope"]["storage_relpath"] =
        json!("/var/lib/secret/factor.parquet");

    let mut bad_capacity = sample_capacity_response();
    bad_capacity["dispatcher"]["remaining_daily_cu"] = json!("8.75e1");

    let bad_stub = Router::new()
        .route(
            FACTOR_SCREENER,
            get(move || {
                let b = bad_screener.clone();
                async move { Json(b) }
            }),
        )
        .route(
            RESEARCH_CATALOG,
            get(move || {
                let b = bad_catalog.clone();
                async move { Json(b) }
            }),
        )
        .route(
            RESEARCH_CAPACITY,
            get(move || {
                let b = bad_capacity.clone();
                async move { Json(b) }
            }),
        );
    let web_bad = Gateway::new(bad_stub).await;
    for path in [FACTOR_SCREENER, RESEARCH_CATALOG, RESEARCH_CAPACITY] {
        web_bad
            .json(
                web_bad.admin(Request::get(path)),
                Value::Null,
                StatusCode::BAD_GATEWAY,
            )
            .await;
    }
}

#[tokio::test]
async fn lightweight_library_summary_filters_without_heavy_rows_while_keeping_library_compatible() {
    let scratch = tempfile::tempdir().unwrap();
    let result = std::process::Command::new("python3")
        .args([
            "-I",
            "-B",
            "tests/test_research_library_sources.py",
            "--sample",
        ])
        .arg(scratch.path())
        .output()
        .unwrap();
    assert!(result.status.success());
    let file = scratch.path().join("published/library.json");
    let web = Gateway::with_library("http://127.0.0.1:1".into(), Some(&file));

    // Original /api/v1/research/library remains 100% unchanged and still rejects query strings with 422.
    let full = web.get(LIBRARY_PATH).await;
    assert_eq!(full["version"], 2);
    assert!(!full["tables"][0]["rows"].as_array().unwrap().is_empty());
    web.json(
        web.admin(Request::get(format!("{LIBRARY_PATH}?limit=1"))),
        Value::Null,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;

    // Lightweight /api/v1/research/library/summary returns counts & metadata without section body or table rows!
    let summary = web.get(&format!("{LIBRARY_SUMMARY_PATH}?limit=10")).await;
    assert_eq!(summary["version"], 2);
    assert_eq!(
        summary["document_count"],
        full["documents"].as_array().unwrap().len()
    );
    assert_eq!(
        summary["table_count"],
        full["tables"].as_array().unwrap().len()
    );
    assert!(summary["documents"][0]["section_count"].as_u64().unwrap() >= 1);
    assert!(summary["documents"][0].get("sections").is_none());
    assert!(summary["tables"][0]["row_count"].as_u64().unwrap() >= 1);
    assert!(summary["tables"][0].get("rows").is_none());

    let no_match = web
        .get(&format!(
            "{LIBRARY_SUMMARY_PATH}?research_id=nonexistent-card"
        ))
        .await;
    assert_eq!(no_match["cards"], json!([]));
    assert!(no_match["card_count"].as_u64().unwrap() >= 1);
}

#[test]
fn exported_openapi_includes_all_w4a_endpoints_with_zero_float_money_or_metrics() {
    let spec = crate::openapi();
    for (path, expected_schema) in [
        ("/api/v1/market/radar/watermarks", "RadarWatermarksResponse"),
        (
            "/api/v1/market/radar/option-overlay",
            "OptionOverlayResponse",
        ),
        (FACTOR_SCREENER, "FactorScreenerResponse"),
        (RESEARCH_CATALOG, "ResearchCatalogPage"),
        (RESEARCH_LINEAGE, "ResearchLineageResponse"),
        (RESEARCH_CAPACITY, "ResearchCapacityResponse"),
        (LIBRARY_SUMMARY_PATH, "ResearchLibrarySummary"),
    ] {
        let get_op = &spec["paths"][path]["get"];
        assert!(get_op.is_object(), "missing GET {path} in web OpenAPI");
        assert_eq!(
            get_op["security"],
            json!([{"adminBearer": []}, {"adminSession": []}]),
            "missing admin security on {path}"
        );
        assert_eq!(
            get_op["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            format!("#/components/schemas/{expected_schema}")
        );
    }

    fn assert_no_float(node: &Value, trail: &str) {
        match node {
            Value::Object(map) => {
                if let Some(t) = map.get("type") {
                    assert_ne!(t, "number", "float/number schema leak at {trail}");
                    if let Some(arr) = t.as_array() {
                        assert!(
                            !arr.iter().any(|x| x == "number"),
                            "nullable float schema leak at {trail}"
                        );
                    }
                }
                if let Some(fmt) = map.get("format").and_then(Value::as_str) {
                    assert!(
                        !matches!(fmt, "float" | "double"),
                        "float format leak at {trail}"
                    );
                }
                for (k, v) in map {
                    assert_no_float(v, &format!("{trail}/{k}"));
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    assert_no_float(item, &format!("{trail}[{i}]"));
                }
            }
            _ => {}
        }
    }

    let schemas = &spec["components"]["schemas"];
    for name in [
        "RadarDecimalText",
        "ResearchDecimalText",
        "RadarSourceWatermark",
        "PartitionReceiptDrilldown",
        "DayPartitionReceipt",
        "RadarWatermarksResponse",
        "OptionOverlayResponse",
        "MatrixFinding",
        "CanonicalObjectRef",
        "FactorScreenerResponse",
        "ResearchCatalogPage",
        "ResearchLineageResponse",
        "ResearchCapacityResponse",
        "ResearchLibrarySummary",
    ] {
        assert!(schemas[name].is_object(), "missing schema {name}");
        assert_no_float(&schemas[name], name);
    }
}
