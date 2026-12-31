use super::*;

const PAGE: &str = "/api/v1/market/radar?scope=expiring&symbol=SYNTH&offset=0&limit=10";
const OI: &str = "/api/v1/market/radar/interest?root=SYNTH&expiry=2026-12-16&session_date=2026-12-16&compare_date=2026-12-15";
fn policy() -> Value {
    json!({"source":"thetadata","product":"options","license":"synthetic","display_live":true,
        "record_local":true,"derive_non_display":true,"backup_personal_drive":false})
}
fn page() -> Value {
    json!({
        "access":[policy()],"generated_at":"2026-12-16T15:00:00Z","session":"2026-12-16","minute":600,"close_minute":960,
        "regular":true,"ib":"disabled","theta":"connected","history":"disabled","minutes":"disabled",
        "expirations":"connected","positions":"disabled",
        "budget":{"lines":100,"reserve":5,"core":20,"locked":10,"premarket":30,"expiring":15,"flow":20,"hold_minutes":15,"replacement_margin":10},
        "totals":{"universe":12,"candidates":3,"daily_ready":0,"selected":3,"subscribed":0,"effective_capacity":95,"live":0,"ready":0,
            "blocked":0,"protected_overflow":0,"expiring":1,"premarket":0,"alerts":1,"trades":"24",
            "corrections":"0","invalid":"0","backfilled":0,"backfill_errors":0},
        "matched":1,"offset":0,
        "rows":[{"symbol":"SYNTH","group":"flow","score":71,"core":false,"locked":false,"watched":false,"expiring":true,
            "series":[{"root":"SYNTH","expiry":"2026-12-16"}],
            "premarket":null,"flow_at":35000000,"alert_count":1,"zero_volume":"123","gross_premium":"9007199254740993.123",
            "selected_since":35100000,"state":"pending","price":null,"quote_ms":null,"latest":null,"ready":false,"consecutive":0,"history_stopped":false}],
        "alerts":[{"symbol":"SYNTH","root":"SYNTH","session":"2026-12-16","expiry":"2027-02-19","strike":"51.25",
            "right":"C","ms":35000000,"sequence":"-105","exchange":8,"condition":18,"kind":"block","taker":"buy",
            "contracts":"1100","price":"1.254","premium_estimate":"137940","bid":"1.25","ask":"1.254","quote_age_ms":80,
            "inferred_dealer_change":"-1100","cluster_premium":null}],
        "signals":[],"changes":[],"review":null
    })
}
fn interest() -> Value {
    json!({
        "access":policy(),"root":"SYNTH","expiry":"2026-12-16",
        "current":{"published":"2026-12-16","business_date":"2026-12-15","contracts":1,"calls":"9007199254740993","puts":null},
        "previous":{"published":"2026-12-15","business_date":"2026-12-14","contracts":1,"calls":"9007199254740991","puts":null},
        "matched":1,"call_change":"2","put_change":null,"truncated":false,
        "rows":[{"strike":"100.5","right":"C","current":"9007199254740993","previous":"9007199254740991","change":"2"}]
    })
}
#[tokio::test]
async fn radar_authorized_reads_keep_precision_and_reject_conflicting_data() {
    let mut denied = page();
    denied["access"][0]["display_live"] = json!(false);
    let mut wrong = page();
    wrong["rows"][0]["symbol"] = json!("OTHER");
    let mut fabricated = page();
    fabricated["rows"][0]["state"] = json!("live");
    let mut invalid = page();
    invalid["alerts"][0]["price"] = json!("2e6");
    let mut cross = page();
    cross["alerts"][0]["symbol"] = json!("OTHER");
    let mut bad_grant = page();
    bad_grant["access"][0]["product"] = json!("underlying");
    let mut bad_day = interest();
    bad_day["current"]["published"] = json!("2026-12-14");
    let mut wrong_change = interest();
    wrong_change["rows"][0]["change"] = json!("1");
    let fixture = Fixture::start(vec![
        Exchange::ok(PAGE.into(), page()),
        Exchange::ok(OI.into(), interest()),
        Exchange::ok(PAGE.into(), denied),
        Exchange::ok(PAGE.into(), wrong),
        Exchange::ok(PAGE.into(), fabricated),
        Exchange::ok(PAGE.into(), invalid),
        Exchange::ok(PAGE.into(), cross),
        Exchange::ok(PAGE.into(), bad_grant),
        Exchange::ok(OI.into(), bad_day),
        Exchange::ok(OI.into(), wrong_change),
    ])
    .await;
    assert_eq!(fixture.get_json(PAGE, StatusCode::OK).await, page());
    assert_eq!(fixture.get_json(OI, StatusCode::OK).await, interest());
    assert_eq!(
        fixture.get_json(PAGE, StatusCode::FORBIDDEN).await["error"]["code"],
        "market_display_denied"
    );
    for path in [PAGE, PAGE, PAGE, PAGE, PAGE, OI, OI] {
        assert_eq!(
            fixture.get_json(path, StatusCode::BAD_GATEWAY).await["error"]["code"],
            "finance_invalid_response"
        );
    }
    fixture.upstream_expectations_met();
}
#[tokio::test]
async fn radar_binds_grants_roots_and_exact_daily_aggregates() {
    let mut cases = Vec::new();
    for (pointer, value) in [
        ("/rows/0/series/0/root", json!("OTHER")),
        ("/rows/0/series/0/expiry", json!("2026-12-17")),
        ("/rows/0/consecutive", json!(5)),
        ("/rows/0/history_stopped", json!(true)),
        ("/minutes", json!("connected")),
        ("/totals/backfilled", json!(1)),
        ("/totals/expiring", json!(0)),
        ("/totals/selected", json!(0)),
        ("/alerts/0/root", json!("OTHER")),
        ("/alerts/0/kind", json!("complex")),
        ("/alerts/0/inferred_dealer_change", json!("100")),
        ("/alerts/0/quote_age_ms", json!(1501)),
        ("/alerts/0/taker", json!("unknown")),
    ] {
        let mut p = page();
        *p.pointer_mut(pointer).unwrap() = value;
        cases.push((PAGE, p));
    }
    for (pointer, value) in [
        ("/current/calls", json!("1")),
        ("/current/puts", json!("0")),
        ("/current/contracts", json!(3)),
        ("/call_change", json!("-5")),
        ("/truncated", json!(true)),
        ("/matched", json!(0)),
    ] {
        let mut p = interest();
        *p.pointer_mut(pointer).unwrap() = value;
        cases.push((OI, p));
    }
    let fixture = Fixture::start(
        cases
            .iter()
            .map(|(path, body)| Exchange::ok((*path).into(), body.clone()))
            .collect(),
    )
    .await;
    for (path, _) in cases {
        fixture.get_json(path, StatusCode::BAD_GATEWAY).await;
    }
    fixture.upstream_expectations_met();
}

#[tokio::test]
async fn radar_keeps_am_series_and_distinguishes_missing_from_zero() {
    let mut p = page();
    p["rows"][0]["symbol"] = json!("VIX");
    p["rows"][0]["series"][0] = json!({"root":"VIXW","expiry":"2026-12-17"});
    p["alerts"][0]["symbol"] = json!("VIX");
    p["alerts"][0]["root"] = json!("VIXW");
    let path = PAGE.replace("SYNTH", "VIX");
    let mut o = interest();
    o["current"]["contracts"] = json!(2);
    o["current"]["puts"] = json!("0");
    o["rows"]
        .as_array_mut()
        .unwrap()
        .push(json!({"strike":"100.5","right":"P","current":"0","previous":null,"change":null}));
    let fixture = Fixture::start(vec![
        Exchange::ok(path.clone(), p.clone()),
        Exchange::ok(OI.into(), o.clone()),
    ])
    .await;
    assert_eq!(fixture.get_json(&path, StatusCode::OK).await, p);
    assert_eq!(fixture.get_json(OI, StatusCode::OK).await, o);
    fixture.upstream_expectations_met();
}

#[tokio::test]
async fn radar_query_validation_precedes_any_upstream_request() {
    let gateway = Gateway::new("http://127.0.0.1:1".into());
    for path in [
        "/api/v1/market/radar?scope=any",
        "/api/v1/market/radar?symbol=BAD%2FROOT",
        "/api/v1/market/radar?symbol=A&symbol=B",
        "/api/v1/market/radar?limit=0",
        "/api/v1/market/radar?offset=100001",
        "/api/v1/market/radar?secret=x",
        "/api/v1/market/radar/interest?root=SYNTH&expiry=2026-12-16&compare_date=2027-01-01",
        "/api/v1/market/radar/interest?root=SYNTH&expiry=2026-02-29",
    ] {
        assert_eq!(
            gateway.get_json(path, StatusCode::BAD_REQUEST).await["error"]["code"],
            "invalid_market_request"
        );
    }
}
#[tokio::test]
async fn radar_source_absence_does_not_trip_the_shared_circuit() {
    for path in [PAGE, OI] {
        super::options::check_unconfigured_source(path, path).await;
    }
}

#[test]
fn radar_openapi_is_admin_only() {
    let spec = crate::openapi();
    assert_eq!(
        spec["components"]["schemas"]["RadarScope"]["enum"],
        json!([
            "all",
            "selected",
            "live",
            "expiring",
            "flow",
            "premarket",
            "waiting"
        ])
    );
    for (path, schema) in [
        (PAGE, "RadarResponse"),
        (OI, "RadarOiWindow"),
        (ARCHIVE, "RadarAlertPage"),
    ] {
        let op = &spec["paths"][path.split('?').next().unwrap()]["get"];
        assert_eq!(
            op["security"],
            json!([{"adminBearer":[]},{"adminSession":[]}])
        );
        assert_eq!(
            op["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            format!("#/components/schemas/{schema}")
        );
    }
}

const ARCHIVE: &str = "/api/v1/market/radar/alerts?session_date=2026-12-16&symbol=SYNTH&expiry=2027-02-19&kind=block&taker=buy&min_premium=100000";
fn alert_page() -> Value {
    json!({"session":"2026-12-16","access":policy(),"rows":page()["alerts"],
    "coverage":{"first_ms":34900000,"last_ms":35000000,"interruptions":2,"connections":3,"late":2},"next_cursor":null})
}
#[tokio::test]
async fn archive_order_distinguishes_prints_that_only_differ_by_condition() {
    let mut both = alert_page();
    let first = both["rows"][0].clone();
    let mut second = first.clone();
    second["condition"] = json!(0);
    // The condition-18 digest sorts above condition 0 for this fixture.
    both["rows"] = json!([first, second]);
    let mut duplicate = both.clone();
    duplicate["rows"][1] = first;
    let f = Fixture::start(vec![
        Exchange::ok(ARCHIVE.into(), both.clone()),
        Exchange::ok(ARCHIVE.into(), duplicate),
    ])
    .await;
    assert_eq!(f.get_json(ARCHIVE, StatusCode::OK).await, both);
    f.get_json(ARCHIVE, StatusCode::BAD_GATEWAY).await;
    f.upstream_expectations_met();
}
#[tokio::test]
async fn filtered_archive_preserves_exact_amounts_and_binds_every_filter() {
    let mut cases = vec![];
    for (pointer, value) in [
        ("/session", json!("2026-12-15")),
        ("/coverage/first_ms", json!(35000001)),
        ("/coverage/last_ms", json!(34900001)),
        ("/coverage/interruptions", json!(4)),
        ("/rows/0/expiry", json!("2027-04-21")),
        (
            "/rows/0/premium_estimate",
            json!("99999.999999999999999999"),
        ),
        ("/rows/0/condition", json!(146)),
        ("/rows/0/kind", json!("auction")),
        ("/next_cursor", json!("20261216.35000000.bad")),
    ] {
        let mut data = alert_page();
        *data.pointer_mut(pointer).unwrap() = value;
        cases.push(data);
    }
    let count = cases.len();
    let mut script = vec![Exchange::ok(ARCHIVE.into(), alert_page())];
    script.extend(
        cases
            .into_iter()
            .map(|body| Exchange::ok(ARCHIVE.into(), body)),
    );
    let fixture = Fixture::start(script).await;
    assert_eq!(
        fixture.get_json(ARCHIVE, StatusCode::OK).await,
        alert_page()
    );
    for _ in 0..count {
        assert_eq!(
            fixture.get_json(ARCHIVE, StatusCode::BAD_GATEWAY).await["error"]["code"],
            "finance_invalid_response"
        );
    }
    fixture.upstream_expectations_met();
}
#[tokio::test]
async fn archive_bad_cursor_or_threshold_does_not_reach_source() {
    let gateway = Gateway::new("http://127.0.0.1:1".into());
    for p in [
        "min_premium=1e4",
        "min_premium=-1",
        "symbol=U12345",
        "before=bad",
        "taker=ask",
        "expiry=2020-03-10",
    ] {
        let path = format!("/api/v1/market/radar/alerts?session_date=2026-12-16&{p}");
        gateway.get_json(&path, StatusCode::BAD_REQUEST).await;
    }
    super::options::check_unconfigured_source(ARCHIVE, ARCHIVE).await;
}

#[tokio::test]
async fn scanner_filters_and_empty_unsupported_board_round_trip_on_the_admin_route() {
    let path =
        "/api/v1/market/radar?scope=waiting&focus=scanned&board=HOT_BY_VOLUME&offset=0&limit=10";
    let mut clean = page();
    let mut access = policy();
    access["source"] = json!("ibkr");
    access["product"] = json!("underlying");
    clean["access"].as_array_mut().unwrap().push(access);
    clean["budget"]["scanner"] = json!(20);
    clean["ib"] = json!("connected");
    clean["matched"] = json!(0);
    clean["rows"] = json!([]);
    clean["motion"] = json!({"measured":0,"up":0,"down":0});
    clean["scanner"] = json!({"seen":3,"matched":0,"live":0,"selected":0,"multiple":0,"rows_per_board":50,
        "boards":[{"code":"HOT_BY_VOLUME","state":"unsupported","updated_ms":null,"matched":0,"live":0,"selected":0}]});
    let mut errors = Vec::new();
    for (key, wrong) in [
        ("/ib", json!("disabled")),
        ("/budget/scanner", json!(96)),
        ("/scanner/seen", json!(13)),
        ("/scanner/rows_per_board", json!(51)),
        ("/scanner/boards/0/matched", json!(2)),
        ("/scanner/boards/0/state", json!("active")),
        ("/scanner/boards/0/updated_ms", json!(39999000)),
        ("/motion/up", json!(1)),
        ("/matched", json!(1)),
    ] {
        let mut bad = clean.clone();
        *bad.pointer_mut(key).unwrap() = wrong;
        errors.push(Exchange::ok(path.into(), bad));
    }
    let count = errors.len();
    let mut seq = vec![Exchange::ok(path.into(), clean.clone())];
    seq.extend(errors);
    let fixture = Fixture::start(seq).await;
    assert_eq!(fixture.get_json(path, StatusCode::OK).await, clean);
    for _ in 0..count {
        fixture.get_json(path, StatusCode::BAD_GATEWAY).await;
    }
    fixture.upstream_expectations_met();
    let gateway = Gateway::new("http://127.0.0.1:1".into());
    for tail in [
        "board=VIX",
        "board=TOP_PERC_GAIN&board=HOT_BY_VOLUME",
        "focus=unknown",
    ] {
        gateway
            .get_json(
                &format!("/api/v1/market/radar?{tail}"),
                StatusCode::BAD_REQUEST,
            )
            .await;
    }
}

#[tokio::test]
async fn radar_accepts_only_a_dated_euro_contract_with_numeric_prefix() {
    let path = "/api/v1/market/radar?symbol=6E-20270315";
    let mut data = page();
    data["access"][0]["source"] = "ibkr".into();
    data["access"][0]["product"] = "underlying".into();
    data["theta"] = "disabled".into();
    data["ib"] = "connected".into();
    data["expirations"] = "disabled".into();
    data["alerts"] = json!([]);
    data["totals"]["alerts"] = 0.into();
    data["totals"]["expiring"] = 0.into();
    data["totals"]["trades"] = "0".into();
    let row = &mut data["rows"][0];
    row["symbol"] = "6E-20270315".into();
    row["expiring"] = false.into();
    row["series"] = json!([]);
    row["flow_at"] = Value::Null;
    row["alert_count"] = 0.into();
    row["zero_volume"] = "0".into();
    row["gross_premium"] = "0".into();
    let f = Fixture::start(vec![Exchange::ok(path.into(), data.clone())]).await;
    assert_eq!(f.get_json(path, StatusCode::OK).await, data);
    for malformed in [
        "6E",
        "6E-20270229",
        "6E-202703",
        "6E-20270315-X",
        "7E-20270315",
    ] {
        f.get_json(
            &path.replace("6E-20270315", malformed),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    f.upstream_expectations_met();
}
