use super::*;
use crate::strategy_lab::STUDY_CURVE;
use sha2::{Digest, Sha256};

fn digest(data: &Value) -> String {
    let mut value = data.clone();
    value.sort_all_objects();
    format!("{:x}", Sha256::digest(format!("{value}\n")))
}

fn enhanced_fixture() -> (Router, HeaderValue, tempfile::TempDir) {
    let (app, admin, dir) = fixture(None);
    fs::write(
        dir.path().join("python"),
        r#"#!/usr/bin/python3 -I
import json,os,pathlib,sys
root=pathlib.Path(os.environ['FERTILE_LAB_ROOT'])
assert sys.argv[5]=='study-curve'
assert 'FERTILE_ENABLE_ACCOUNTS' not in os.environ
query=json.load(sys.stdin)
assert query==dict(study='s',number=1,digest='b'*64,trial=0)
assert type(query['trial'])==type(query['number'])==int
(root/'invoked').touch()
print((root/'curve.json').read_text())
"#,
    )
    .unwrap();
    (app, admin, dir)
}

fn points(n: usize) -> Value {
    let first = chrono::NaiveDate::from_ymd_opt(2020, 1, 1).unwrap();
    Value::Array((0..n).map(|i| json!({
        "date":first + chrono::Days::new(i as u64),
        "total_return":if i==0 {"0"} else {"0.01234567890123456789012345678901234"},
        "drawdown":"0","benchmark_return":if i==0 {"0"} else {"-0.01111111111111111111111111111111111"}
    })).collect())
}

#[tokio::test]
async fn enhanced_curve_is_private_strict_and_bound_to_the_review() {
    let (app, admin, dir) = enhanced_fixture();
    let uri = format!(
        "{STUDY_CURVE}?study=s&number=1&digest={}&trial=0",
        "b".repeat(64)
    );
    let get = |path: &str| Request::get(path).header(header::AUTHORIZATION, &admin);
    for req in [Request::get(&uri), Request::head(&uri)] {
        let r = send(&app, req, Body::empty()).await;
        assert_eq!(r.status(), 401);
        assert_no_store(&r);
    }
    for bad in [
        STUDY_CURVE.to_owned(),
        format!("{uri}&trial=0"),
        format!("{uri}&file=foo"),
        uri.replace("trial=0", "trial=32"),
        uri.replace("number=1", "number=0"),
        uri.replace("study=s", "study=..%2Fdata"),
        uri.replace("digest=b", "digest=B"),
        uri.replace("study=s", "study=u123456"),
        uri.replace("trial=0", "trial=1.5"),
    ] {
        let r = send(&app, get(&bad), Body::empty()).await;
        assert_eq!(r.status(), 422, "{bad}");
        assert_no_store(&r);
    }
    assert!(!dir.path().join("invoked").exists());
    let file = dir.path().join("curve.json");
    let series = points(1500);
    let detail = json!({"schema":"strategy-curve.v1","study":"s","number":1,
        "digest":"b".repeat(64),"trial":0,"label":"合成","original_points":1561,
        "curve_digest":digest(&series),"validation_start":series[1100]["date"],"curve":series});
    fs::write(&file, detail.to_string()).unwrap();
    let r = send(&app, get(&uri), Body::empty()).await;
    assert_eq!(r.status(), 200);
    assert_no_store(&r);
    let bytes = to_bytes(r.into_body(), 4 * 1024 * 1024).await.unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), detail);
    for (key, value) in [
        ("/trial", json!(1)),
        ("/number", json!(2)),
        ("/digest", json!("c".repeat(64))),
        ("/label", json!("/private/PRIVATE_VALUE")),
        ("/original_points", json!(1499)),
        ("/curve_digest", json!("e".repeat(64))),
        ("/curve/1/total_return", json!("0.5")),
        ("/validation_start", json!("2031-01-01")),
        ("/curve/0/benchmark_return", json!(null)),
    ] {
        let mut bad = detail.clone();
        *bad.pointer_mut(key).unwrap() = value;
        fs::write(&file, bad.to_string()).unwrap();
        let r = send(&app, get(&uri), Body::empty()).await;
        assert_eq!(r.status(), 502, "{key}");
        assert_no_store(&r);
        assert!(!response_json(r).await.to_string().contains("PRIVATE_VALUE"));
    }
}

#[test]
fn private_curves_and_exact_summary_diagnostics_are_in_the_contract() {
    let spec = serde_json::to_value(crate::openapi()).unwrap();
    let route = &spec["paths"][STUDY_CURVE];
    assert_eq!(route["get"]["operationId"], "strategyLabStudyCurve");
    assert!(route.get("post").is_none());
    assert_eq!(route["get"]["parameters"].as_array().unwrap().len(), 4);
    let types = &spec["components"]["schemas"];
    for (ty, field, limit) in [
        ("LabTrial", "curve", 1500),
        ("LabResult", "equity_curve", 1500),
        ("LabModel", "loss_curve", 1500),
        ("LabModel", "feature_importance", 32),
        ("LabModel", "calibration_bins", 80),
    ] {
        assert_eq!(
            types[ty]["properties"][field]["maxItems"], limit,
            "{ty}.{field}"
        );
    }
    for ty in ["LabStudy", "LabModel", "LabFactor", "LabStrategy"] {
        assert!(types[ty]["properties"]["object_ref"].is_object());
    }
}

fn seal(round: &mut Value) {
    round.as_object_mut().unwrap().remove("digest");
    round["digest"] = json!(digest(round));
}

fn paged_study() -> Value {
    let mut book = ledger();
    let study = &mut book["studies"][0];
    let mut header = study.clone();
    header.as_object_mut().unwrap().remove("rounds");
    study["object_ref"] = json!({"kind":"study_run","id":"s","version":"1",
        "digest":format!("sha256:{}",digest(&header))});
    let round = &mut study["rounds"][0];
    round["plan_digests"] = json!(["a".repeat(64)]);
    round["transfer_requests"] = json!(["b".repeat(64)]);
    round["data"]["first_signal"] = json!("2026-01-13");
    round["data"]["first_settlement"] = json!("2026-01-19");
    let trial = &mut round["trials"][0];
    trial["replayable"] = json!(false);
    trial["holding_bars"] = json!(3);
    trial["missing_signals"] = json!(1);
    trial["missing_labels"] = json!(1);
    trial["result"]["validation_start"] = json!("2026-01-19");
    for field in ["/horizon_groups/0", "/result/factors/0/quintiles/0"] {
        *trial.pointer_mut(field).unwrap() = json!({"bucket":1,"count":0,"mean_return":null});
    }
    let days = (1..=13).chain(19..=23);
    let curve = Value::Array(
        days.map(|day| {
            json!({"date":format!("2026-01-{day:02}"),
        "total_return":if day==1 {"0"} else {"-0.0123456789012345678"},
        "drawdown":if day==1 {"0"} else {"0.0123456789012345678"}})
        })
        .collect(),
    );
    trial["curve"] = curve.clone();
    trial["result"]["equity_curve"] = curve;
    seal(round);
    book
}

#[tokio::test]
async fn validation_ranking_requires_funded_trades_within_the_reported_window() {
    let (app, admin, dir) = fixture(None);
    let file = dir.path().join("studies.json");
    for (total, funded, reported, ranked, status) in [
        (1, 0, Value::Null, Value::Null, 200),
        (1, 0, json!("0"), Value::Null, 200),
        (1, 0, json!("0"), json!("0"), 502),
        (1, 1, json!("-0.2"), json!("0.2"), 502),
        (0, 1, json!("-0.2"), json!("-0.2"), 502),
        (18, 1, json!("-0.2"), json!("-0.2"), 502),
    ] {
        let mut book = ledger();
        let trial = &mut book["studies"][0]["rounds"][0]["trials"][0];
        trial["result"]["metrics"]["trades"] = json!(total);
        trial["result"]["validation_metrics"]["trades"] = json!(funded);
        trial["result"]["validation_metrics"]["sharpe"] = reported;
        trial["result"]["validation_sharpe"] = ranked;
        trial["funnel"]["funded"] = json!(funded);
        trial["segments"][0]["trades"] = json!(funded);
        trial["stops"] = json!(0);
        fs::write(&file, book.to_string()).unwrap();
        let response = send(
            &app,
            Request::get(STUDIES).header(header::AUTHORIZATION, &admin),
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), status);
        assert_no_store(&response);
        if status == 200 {
            assert_eq!(response_json(response).await, book);
        }
    }
}

#[tokio::test]
async fn visible_rounds_must_link_even_when_individually_sealed_and_out_of_order() {
    let (app, admin, dir) = fixture(None);
    let file = dir.path().join("studies.json");
    let mut book = paged_study();
    let first = book["studies"][0]["rounds"][0].clone();
    let round = |number: u32, parent: Value| {
        let mut item = first.clone();
        item["number"] = json!(number);
        item["parent"] = parent;
        seal(&mut item);
        item
    };
    let second = round(2, first["digest"].clone());
    let third = round(3, second["digest"].clone());
    for (rounds, status) in [
        (json!([third, first, second]), 200),
        (json!([third, first]), 200),
        (json!([second]), 200),
        (json!([round(1, json!("e".repeat(64)))]), 502),
        (json!([round(2, Value::Null)]), 502),
        (json!([round(2, json!("e".repeat(64))), first]), 502),
        (json!([first, round(3, first["digest"].clone())]), 502),
    ] {
        book["studies"][0]["rounds"] = rounds;
        fs::write(&file, book.to_string()).unwrap();
        let response = send(
            &app,
            Request::get(STUDIES).header(header::AUTHORIZATION, &admin),
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), status);
        assert_no_store(&response);
        let body = response_json(response).await;
        if status == 200 {
            assert_eq!(body, book);
        } else {
            assert!(!body.to_string().contains(first["digest"].as_str().unwrap()));
        }
    }
}

#[tokio::test]
async fn pagination_preserves_study_identity_and_sparse_full_window_counts() {
    let (app, admin, dir) = fixture(None);
    let file = dir.path().join("studies.json");
    let older = paged_study();
    let mut newer = older.clone();
    let next = "e".repeat(64);
    newer["next_cursor"] = json!(next);
    let round = &mut newer["studies"][0]["rounds"][0];
    round["parent"] = round["digest"].take();
    round["number"] = json!(2);
    round["trials"][0]["result"]
        .as_object_mut()
        .unwrap()
        .remove("equity_curve");
    seal(round);
    for (data, url) in [
        (&newer, STUDIES.to_owned()),
        (&older, format!("{STUDIES}?cursor={next}")),
    ] {
        fs::write(&file, data.to_string()).unwrap();
        let r = send(
            &app,
            Request::get(url).header(header::AUTHORIZATION, &admin),
            Body::empty(),
        )
        .await;
        assert_eq!(r.status(), 200);
        assert_no_store(&r);
        assert_eq!(response_json(r).await, *data);
    }
    for (field, value) in [
        ("/plan_digests", json!(["a".repeat(64), "a".repeat(64)])),
        ("/transfer_requests", json!(["short"])),
        ("/data/first_signal", json!("2026-01-12")),
        ("/data/observations_only", json!(true)),
        ("/data/domain", json!("fixed-holdout")),
        ("/trials/0/replayable", json!(true)),
        ("/trials/0/missing_labels", json!(0)),
        ("/trials/0/missing_signals", json!(2)),
        ("/trials/0/holding_bars", json!(100001)),
        ("/trials/0/result/equity_curve/2/drawdown", json!("0.03")),
        ("/trials/0/result/validation_start", json!("2026-01-20")),
        ("/trials/0/curve_digest", json!("a".repeat(64))),
        (
            "/trials/0/curve/0/at",
            json!("2026-01-01T00:00:00.000000000Z"),
        ),
        ("/digest", json!("2".repeat(64))),
        ("/object_ref/id", json!("unrelated")),
        (
            "/object_ref/digest",
            json!(format!("sha256:{}", "a".repeat(64))),
        ),
    ] {
        let mut bad = older.clone();
        let study = &mut bad["studies"][0];
        if field.starts_with("/object_ref/") {
            *study.pointer_mut(field).unwrap() = value;
        } else {
            let round = &mut study["rounds"][0];
            match field {
                "/data/observations_only" => round["data"]["observations_only"] = value,
                "/trials/0/curve_digest" => round["trials"][0]["curve_digest"] = value,
                "/trials/0/curve/0/at" => round["trials"][0]["curve"][0]["at"] = value,
                _ => *round.pointer_mut(field).unwrap() = value,
            }
            if field != "/digest" {
                seal(round);
            }
        }
        fs::write(&file, bad.to_string()).unwrap();
        let r = send(
            &app,
            Request::get(STUDIES).header(header::AUTHORIZATION, &admin),
            Body::empty(),
        )
        .await;
        assert_eq!(r.status(), 502, "{field}");
        assert_no_store(&r);
    }
}

#[tokio::test]
async fn diagnostics_compare_long_signed_decimals_and_reject_unbound_evidence() {
    let (app, admin, dir) = fixture(None);
    let get = || Request::get(STUDIES).header(header::AUTHORIZATION, &admin);
    let file = dir.path().join("studies.json");
    let mut page = ledger();
    let low = "0.09403575672401354599094938705282177";
    let high = "0.09403575672401354599094938705282178";
    page["studies"][0]["rounds"][0]["models"] = json!([{
        "id":"risk","version":"1","digest":"c".repeat(64),"architecture":"synthetic",
        "object_ref":{"kind":"model_artifact","id":"risk","version":"1","digest":format!("sha256:{}","c".repeat(64))},
        "strategy_id":null,"strategy_version":null,"trained_through":"2026-01-02","inputs":["change"],
        "outputs":[{"role":"forecast","horizon":1,"name":"forecast_return","unit":"ratio","limit":null}],
        "venue":"simulated_colab","validation_loss":high,"loss_limit":low,"meets_threshold":false,
        "loss_curve":[{"epoch":1,"train_loss":high},{"epoch":2,"train_loss":low,"validation_loss":high}],
        "feature_importance":[{"feature":"change","importance":format!("-{low}")}],
        "calibration_bins":[{"output":"forecast_return","count":1,"predicted":low,"observed":"-0.02"},
            {"output":"forecast_return","count":1,"predicted":high,"observed":"0.01"}]
    }]);
    fs::write(&file, page.to_string()).unwrap();
    let r = send(&app, get(), Body::empty()).await;
    assert_eq!(r.status(), 200);
    assert_eq!(response_json(r).await, page);
    for (field, value) in [
        ("/object_ref/version", json!("2")),
        ("/architecture", json!("https://PRIVATE.test")),
        ("/meets_threshold", json!(true)),
        ("/loss_curve/1/epoch", json!(1)),
        ("/loss_curve/1/validation_loss", json!(low)),
        ("/loss_curve/0/train_loss", json!(-1)),
        ("/loss_curve/0/train_loss", json!("1e-8")),
        ("/feature_importance/0/feature", json!("absent")),
        (
            "/feature_importance/0",
            json!({"feature":"change","importance":"1","weights":"PRIVATE"}),
        ),
        ("/calibration_bins/1/predicted", json!(low)),
        (
            "/calibration_bins/1/observed",
            json!("-1.00000000000000000000000000000000001"),
        ),
        ("/calibration_bins/0/output", json!("drawdown")),
        ("/calibration_bins/0/count", json!(500000)),
    ] {
        let mut bad = page.clone();
        *bad["studies"][0]["rounds"][0]["models"][0]
            .pointer_mut(field)
            .unwrap() = value;
        fs::write(&file, bad.to_string()).unwrap();
        let r = send(&app, get(), Body::empty()).await;
        assert_eq!(r.status(), 502, "{field}");
        assert_no_store(&r);
        assert!(!response_json(r).await.to_string().contains("PRIVATE"));
    }
}

#[tokio::test]
async fn minute_bars_need_a_single_ordered_clock_and_exact_boundary() {
    let (app, admin, dir) = enhanced_fixture();
    let uri = format!(
        "{STUDY_CURVE}?study=s&number=1&digest={}&trial=0",
        "b".repeat(64)
    );
    let file = dir.path().join("curve.json");
    let mut series = points(4);
    for i in 0..4 {
        series[i]["date"] = json!("2026-03-01");
        series[i]["at"] = json!(format!("2026-03-01T15:0{i}:00.000000123Z"));
    }
    let detail = json!({"schema":"strategy-curve.v1","study":"s","number":1,
        "digest":"b".repeat(64),"trial":0,"label":"分钟","original_points":4,
        "curve_digest":digest(&series),"validation_start":series[2]["date"],
        "validation_start_at":series[2]["at"],"curve":series});
    for (field, value, expected) in [
        ("/validation_start_at", series[2]["at"].clone(), 200),
        (
            "/validation_start_at",
            json!("2026-03-01T15:02:00.000000124Z"),
            502,
        ),
        ("/curve/0/at", series[1]["at"].clone(), 502),
        ("/curve/3/at", series[0]["at"].clone(), 502),
        ("/curve/3/date", json!("2026-03-02"), 502),
        ("/curve/1/at", json!("2026-03-01T15:01:00Z"), 502),
        (
            "/curve/1/drawdown",
            json!("1.00000000000000000000000000000000001"),
            502,
        ),
        ("/curve/1/benchmark_return", json!("-1"), 502),
    ] {
        let mut data = detail.clone();
        *data.pointer_mut(field).unwrap() = value;
        data["curve_digest"] = json!(digest(&data["curve"]));
        fs::write(&file, data.to_string()).unwrap();
        let r = send(
            &app,
            Request::get(&uri).header(header::AUTHORIZATION, &admin),
            Body::empty(),
        )
        .await;
        assert_eq!(r.status(), expected, "{field}");
        assert_no_store(&r);
        if expected == 200 {
            assert_eq!(response_json(r).await, data);
        }
    }
}

#[tokio::test]
async fn strategy_only_projection_has_its_own_digest_and_never_exposes_nested_benchmarks() {
    let (app, admin, dir) = enhanced_fixture();
    let orig = points(4);
    let mut series = orig.clone();
    for p in series.as_array_mut().unwrap() {
        p.as_object_mut().unwrap().remove("benchmark_return");
    }
    let detail = json!({"schema":"strategy-curve.v1","study":"s","number":1,
        "digest":"b".repeat(64),"trial":0,"label":"限制展示","original_points":4,
        "curve_digest":digest(&orig),"validation_start":series[2]["date"],"curve":series});
    let uri = format!(
        "{STUDY_CURVE}?study=s&number=1&digest={}&trial=0",
        "b".repeat(64)
    );
    let mut leaked = detail.clone();
    leaked["curve"][2]["benchmark_return"] = json!("0.1");
    let mut unmodified = detail.clone();
    unmodified["curve_digest"] = json!(digest(&series));
    for (mut data, tamper, status) in [
        (detail.clone(), false, 200),
        (detail, true, 502),
        (leaked, false, 502),
        (unmodified, false, 502),
    ] {
        data["projection_digest"] = json!(digest(&data));
        if tamper {
            data["curve"][1]["drawdown"] = json!("0.02");
        }
        fs::write(dir.path().join("curve.json"), data.to_string()).unwrap();
        let r = send(
            &app,
            Request::get(&uri).header(header::AUTHORIZATION, &admin),
            Body::empty(),
        )
        .await;
        assert_eq!(r.status(), status);
        assert_no_store(&r);
        if status == 200 {
            assert_eq!(response_json(r).await, data)
        }
    }
    let (app, admin, dir) = fixture(None);
    let base = paged_study();
    for (mode, status) in [
        ("masked", 200),
        ("leak", 502),
        ("tamper", 502),
        ("same", 502),
    ] {
        let mut page = base.clone();
        let row = &mut page["studies"][0]["rounds"][0];
        if mode != "same" {
            row["digest"] = json!("c".repeat(64));
        }
        if mode == "leak" {
            row["trials"][0]["curve"][2]["benchmark_return"] = json!("0.1");
            row["trials"][0]["result"]["equity_curve"][2]["benchmark_return"] = json!("0.1");
        }
        row["projection_digest"] = json!(digest(row));
        if mode == "tamper" {
            row["digest"] = json!("d".repeat(64));
        }
        fs::write(dir.path().join("studies.json"), page.to_string()).unwrap();
        let r = send(
            &app,
            Request::get(STUDIES).header(header::AUTHORIZATION, &admin),
            Body::empty(),
        )
        .await;
        assert_eq!(r.status(), status, "{mode}");
        assert_no_store(&r);
        if status == 200 {
            assert_eq!(response_json(r).await, page)
        }
    }
}
