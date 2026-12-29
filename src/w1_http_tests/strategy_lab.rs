use super::*;
use crate::strategy_lab::{
    ACCOUNT_STRATEGIES, ACTIVATE, BACKTEST, CATALOG as LAB, DEACTIVATE, EXECUTION, FEEDBACK, START,
    STOP, STUDIES,
};
use std::fs;

// The synthetic executable checks the isolated process ABI independently
// of which version of Finance, if any, the test machine has installed.
const CLI: &str = r#"#!/usr/bin/python3 -I
import json, os, sys, pathlib, time
assert sys.argv[1:5] == ['-I','-B','-m','fertile_finance.runtime.strategy_lab']
assert len(sys.argv)==6 and 'PATH' not in os.environ and 'DATABASE_URL' not in os.environ
root=pathlib.Path(os.environ['FERTILE_LAB_ROOT'])
assert root.is_absolute() and os.getcwd()=='/'
op=sys.argv[5]
p=json.load(sys.stdin)
selection={'strategy_id','version','run_id','confirm'}
change=selection|{'channel','binding_revision'}
scope=p.pop('scope',None) if op=='backtest' else None
if op=='studies' and 'cursor' in p:
    cursor=p.pop('cursor')
    if cursor=='f'*64:print('{"error":"conflict"}');sys.exit(2)
    assert cursor=='e'*64
    (root/'page').write_text(cursor)
if scope=='f'*64:print('{"error":"conflict"}');sys.exit(2)
assert set(p)=={'account-strategies':set(),'studies':set(),'feedback':set(),'execution':set(),'execution-start':change,'execution-stop':change,'catalog':set(),'backtest':{'strategy_id','version','config'},'deactivate':selection,'activate':selection}[op]
(root/'invoked').write_text(op)
print('PRIVATE_STDERR',file=sys.stderr)
mode=(root/'mode').read_text()
paper=op=='execution-start' and p['channel']=='paper'
assert os.environ.get('FERTILE_ENABLE_ACCOUNTS')==('1' if paper else None)
if mode=='wait':time.sleep(4)
if mode=='oversize':print('x'*4194305);sys.exit()
if mode=='failure':print('PRIVATE_ERROR');sys.exit(1)
if mode=='forbidden':print('{"error":"forbidden"}');sys.exit(2)
if op=='account-strategies':
    print((root/'account-strategies.json').read_text());sys.exit()
if op=='feedback':
    assert p=={}
    print((root/'feedback.json').read_text());sys.exit()
if op=='studies':
    print((root/'studies.json').read_text());sys.exit()
if op=='catalog':
    out=dict(schema='strategy-lab.v1',documents=[],factors=[],strategies=[],links=[],dataset=None,can_activate=False)
    if mode=='unsafe':out['documents']=[dict(id='d',version='1',title='test',summary='',url='https://docs.google.com@example.test/PRIVATE_URL')]
    if mode=='unknown':out['private_path']='/private/PRIVATE_PATH'
    if mode=='gates':out['factors']=[dict(id='f',version='1',title='A',summary='',formula='a',gate_only=True)]
elif op.startswith('execution'):
    if p:
        assert p['confirm'] is True
        if p['binding_revision']=='f'*64:print('{"error":"conflict"}');sys.exit(2)
    channel=p.get('channel','paper' if mode=='paper' else 'simulate')
    enabled=op=='execution-start'
    status={'execution':'inactive','execution-start':'armed','execution-stop':'stopped'}[op]
    out=dict(strategy_id='s',version='1',run_id='c'*64,binding_revision='e'*64,ready=True,enabled=enabled,channel=channel,status=status,last_receipt=None)
    if mode=='unbound':out=dict(strategy_id=None,version=None,run_id=None,binding_revision=None,ready=False,enabled=False,channel=None,status='unbound',last_receipt=None)
    if mode=='mismatch':out['run_id']='b'*64
    if mode=='channel':out['channel']='paper'
    if mode=='live':out['channel']='live'
    if mode=='revision':out['binding_revision']='x'
    if mode=='private':out['account_id']='PRIVATE_ID'
    if mode=='bad_state':out.update(enabled=True,status='blocked')
    if mode=='blocked':out.update(enabled=False,status='blocked',ready=False)
    if mode=='reconcile':out.update(enabled=False,status='reconcile_required',ready=False)
    if mode in ('entry','close','wrong_receipt','bad_time','private_receipt'):
        r=dict(date='2026-02-20',phase='close' if mode=='close' else 'entry',status='simulated',at_ns='1771597800123456789')
        if mode=='wrong_receipt':r['status']='filled'
        if mode=='bad_time':r['at_ns']='1.1'
        if mode=='private_receipt':r['path']='PRIVATE_PATH'
        out.update(status='executed',enabled=mode=='entry',ready=False,last_receipt=r)
elif op in ('activate','deactivate'):
    assert p.pop('confirm') is True
    out=dict(p,status=('active' if op=='activate' else 'inactive'))
    if mode=='mismatch':out['run_id']='a'*64
else:
    q=[dict(bucket=i,count=2,mean_return=None) for i in range(1,6)]
    stats=dict(sharpe=None,annual_return='0.125',max_drawdown='0.05',p95_drawdown='0.04',total_return='0.1234567890123456789',trades=2)
    out=dict(p,run_id='c'*64,metrics=stats,factors=[dict(id='vol',quintiles=q,p95_drawdown='0.2')],validation_sharpe=None)
    if mode.startswith('split'):
        val=dict(stats,sharpe='-2.5000000000000000000001',annual_return='-0.25',total_return='-0.03420608')
        out.update(validation_metrics=val,validation_sharpe=val['sharpe'],training_periods=9,validation_periods=4)
        if mode=='split_bad':val['annual_return']='Infinity'
        if mode=='split_mismatch':out['validation_sharpe']='2.5'
        if mode=='split_missing':del out['training_periods']
        if mode=='split_zero':out['validation_periods']=0
        if mode=='split_null':out['validation_metrics']=None
    if mode=='unsafe':stats['sharpe']='NaN'
    if mode.startswith('cuts='):out['factors'][0]['cutpoints']=json.loads(mode[5:])
print(json.dumps(out))
"#;

fn fixture(deadline: Option<u64>) -> (Router, HeaderValue, tempfile::TempDir) {
    fixture_for(deadline, false)
}

fn fixture_for(deadline: Option<u64>, accounts: bool) -> (Router, HeaderValue, tempfile::TempDir) {
    let (mut state, admin, dir) = test_state(deadline);
    let path = dir.path().join("python");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&path)
        .unwrap()
        .write_all(CLI.as_bytes())
        .unwrap();
    fs::write(dir.path().join("mode"), "ok").unwrap();
    let cfg = Settings::load(Path::new("config"), |k| match k {
        "WEB_STRATEGY_LAB_PYTHON" => Some(path.display().to_string()),
        "FERTILE_LAB_ROOT" => Some(dir.path().display().to_string()),
        _ => None,
    })
    .unwrap();
    let actual = Arc::make_mut(&mut state.config);
    actual.strategy_lab = cfg.strategy_lab;
    actual.accounts_enabled = accounts;
    actual.server.max_body_bytes = 1024 * 1024;
    (router(state), admin, dir)
}

mod account_strategies;
mod execution;
mod feedback;
mod studies;

fn backtest() -> Value {
    json!({"strategy_id":"s","version":"1","config":{"mode":"linear","weights":["1"],
        "gates":["0"],"threshold":"0","sizing":"fixed_percent","amount":"1","initial_cash":"100",
        "percent":"0.1000000000000001","stop_loss":"0.05","cost_bps":"5",
        "neural":{"weights":[["1"]],"bias":["0"],"output":["1"],"output_bias":"0","activation":"tanh"}}})
}
fn activate() -> Value {
    json!({"strategy_id":"s","version":"1","confirm":true,"run_id":"c".repeat(64)})
}

fn post(path: &str, token: &HeaderValue) -> Builder {
    Request::post(path)
        .header(header::AUTHORIZATION, token)
        .header(header::CONTENT_TYPE, "application/json")
        .header("Idempotency-Key", Uuid::new_v4().to_string())
}

#[tokio::test]
async fn admin_only_even_in_unmanaged_development() {
    let (app, admin, _dir) = test_app();
    for req in [
        Request::get(LAB),
        Request::head(LAB),
        Request::get(STUDIES),
        Request::head(STUDIES),
        Request::get(ACCOUNT_STRATEGIES),
        Request::head(ACCOUNT_STRATEGIES),
        Request::get(FEEDBACK),
        Request::head(FEEDBACK),
        Request::get(EXECUTION),
        Request::head(EXECUTION),
        Request::post(START),
        Request::post(STOP),
        Request::post(ACTIVATE),
        Request::post(DEACTIVATE),
        Request::post(BACKTEST),
    ] {
        let r = send(&app, req, "{".repeat(2048)).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert_no_store(&r);
    }
    let r = send(
        &app,
        Request::get(LAB).header(header::AUTHORIZATION, &admin),
        Body::empty(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_no_store(&r);
    assert_eq!(
        response_json(r).await["error"]["code"],
        "strategy_lab_unavailable"
    );
}

#[tokio::test]
async fn private_contract_and_exact_decimals_survive_the_cli() {
    let (app, admin, dir) = fixture(None);
    let r = send(
        &app,
        Request::get(LAB).header(header::AUTHORIZATION, &admin),
        Body::empty(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_no_store(&r);
    assert_eq!(response_json(r).await["schema"], "strategy-lab.v1");
    let r = send(&app, post(BACKTEST, &admin), backtest().to_string()).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_no_store(&r);
    let result = response_json(r).await;
    assert_eq!(result["config"], backtest()["config"]);
    assert!(result["factors"][0].get("cutpoints").is_none());
    assert_eq!(result["metrics"]["total_return"], "0.1234567890123456789");
    assert_eq!(result["metrics"]["sharpe"], Value::Null);
    let r = send(&app, post(ACTIVATE, &admin), activate().to_string()).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_no_store(&r);
    assert_eq!(response_json(r).await["status"], "active");
    assert_eq!(
        fs::read_to_string(dir.path().join("invoked")).unwrap(),
        "activate"
    );
}

#[tokio::test]
async fn cookie_write_requires_same_origin_and_csrf_before_body() {
    let (app, admin, dir) = fixture(None);
    let login = send(
        &app,
        Request::post(ADMIN_SESSION)
            .header(header::AUTHORIZATION, &admin)
            .header(header::ORIGIN, ORIGIN),
        Body::empty(),
    )
    .await;
    let cookie = login.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let session = response_json(login).await;
    let csrf = session["csrf_token"].as_str().unwrap();
    for path in [ACTIVATE, DEACTIVATE, BACKTEST, START, STOP] {
        let req = || Request::post(path).header(header::COOKIE, &cookie);
        for bad in [
            req().header(header::ORIGIN, ORIGIN),
            req().header(CSRF_HEADER, csrf),
            req()
                .header(header::ORIGIN, "https://untrusted.example.test")
                .header(CSRF_HEADER, csrf),
            post(path, &admin).header(header::ORIGIN, "https://untrusted.example.test"),
        ] {
            let r = send(&app, bad, "{").await;
            assert_eq!(r.status(), StatusCode::FORBIDDEN);
            assert_no_store(&r);
        }
    }
    assert!(!dir.path().join("invoked").exists());
    let r = send(
        &app,
        Request::post(ACTIVATE)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, csrf)
            .header("Idempotency-Key", "confirm")
            .header(header::CONTENT_TYPE, "application/json"),
        activate().to_string(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
}

#[tokio::test]
async fn reject_unknown_fields_query_paths_and_implicit_activation_before_invocation() {
    let (app, admin, dir) = fixture(None);
    let mut bad_paths = backtest();
    bad_paths["config"]["path"] = json!("/private");
    let mut bad_confirm = activate();
    bad_confirm["confirm"] = json!(false);
    let mut bad_amount = backtest();
    bad_amount["config"]["amount"] = json!("1e6");
    let mut bad_id = activate();
    bad_id["strategy_id"] = json!("../private");
    for (req, body) in [
        (
            Request::post(ACTIVATE)
                .header(header::AUTHORIZATION, &admin)
                .header(header::CONTENT_TYPE, "application/json"),
            activate(),
        ),
        (
            post(ACTIVATE, &admin).header("Idempotency-Key", "again"),
            activate(),
        ),
        (
            post(ACTIVATE, &admin),
            json!(["s", "1", "c".repeat(64), true]),
        ),
        (post(ACTIVATE, &admin), bad_confirm),
        (post(ACTIVATE, &admin), bad_id),
        (post(BACKTEST, &admin), bad_amount),
        (post(BACKTEST, &admin), bad_paths),
        (post(&format!("{BACKTEST}?file=x"), &admin), backtest()),
    ] {
        let r = send(&app, req, body.to_string()).await;
        assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_no_store(&r);
    }
    let duplicate = activate()
        .to_string()
        .replacen('{', r#"{"confirm":true,"#, 1);
    let r = send(&app, post(ACTIVATE, &admin), duplicate).await;
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let r = send(&app, post(BACKTEST, &admin), "x".repeat(65537)).await;
    assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(!dir.path().join("invoked").exists());
}

#[tokio::test]
async fn untrusted_replies_are_never_reflected() {
    let (app, admin, dir) = fixture(None);
    for mode in ["unsafe", "unknown", "oversize", "failure"] {
        fs::write(dir.path().join("mode"), mode).unwrap();
        let r = send(
            &app,
            Request::get(LAB).header(header::AUTHORIZATION, &admin),
            Body::empty(),
        )
        .await;
        assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
        assert_no_store(&r);
        assert!(!response_json(r).await.to_string().contains("PRIVATE_"));
    }
    for (mode, path, body, code) in [
        ("unsafe", BACKTEST, backtest(), 502),
        ("mismatch", ACTIVATE, activate(), 502),
        ("forbidden", ACTIVATE, activate(), 403),
    ] {
        fs::write(dir.path().join("mode"), mode).unwrap();
        let r = send(&app, post(path, &admin), body.to_string()).await;
        assert_eq!(r.status(), code);
        assert_no_store(&r);
    }
}

#[tokio::test]
async fn write_deadline_advises_read_before_retry() {
    let (app, admin, dir) = fixture(Some(150));
    fs::write(dir.path().join("mode"), "wait").unwrap();
    let r = send(&app, post(ACTIVATE, &admin), activate().to_string()).await;
    assert_eq!(r.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_no_store(&r);
    assert!(
        response_json(r).await["error"]["message"]
            .as_str()
            .unwrap()
            .contains("catalog")
    );
}

#[tokio::test]
async fn deactivation_and_retries_are_bound_to_the_exact_run() {
    let (app, admin, dir) = fixture(None);
    let make = || {
        Request::post(DEACTIVATE)
            .header(header::AUTHORIZATION, &admin)
            .header(header::CONTENT_TYPE, "application/json")
            .header("Idempotency-Key", "stop-test")
    };
    for _ in 0..2 {
        let r = send(&app, make(), activate().to_string()).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_no_store(&r);
        assert_eq!(response_json(r).await["status"], "inactive");
    }
    let mut other = activate();
    other["run_id"] = json!("b".repeat(64));
    let r = send(&app, make(), other.to_string()).await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    fs::write(dir.path().join("mode"), "mismatch").unwrap();
    let r = send(&app, post(DEACTIVATE, &admin), activate().to_string()).await;
    assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
    assert_no_store(&r);
}

#[test]
fn config_rejects_partial_and_nonprivate_paths() {
    for (python, root) in [
        (None, Some("/lab")),
        (Some("/python"), None),
        (Some("python"), Some("/lab")),
        (Some("/python"), Some("/lab/../elsewhere")),
        (Some("/static/python"), Some("/lab")),
        (Some("/python"), Some("/static/lab")),
        (Some("/python"), Some("/")),
    ] {
        let result = Settings::load(Path::new("config"), |k| match k {
            "WEB_STATIC_ROOT" => Some("/static".into()),
            "WEB_STRATEGY_LAB_PYTHON" => python.map(str::to_string),
            "FERTILE_LAB_ROOT" => root.map(str::to_string),
            _ => None,
        });
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn training_cutpoints_are_optional_exact_and_nondecreasing() {
    let (app, admin, dir) = fixture(None);
    let cuts = json!(["-1.25", "0", "0", "0.0000000000000001"]);
    fs::write(dir.path().join("mode"), format!("cuts={cuts}")).unwrap();
    let r = send(&app, post(BACKTEST, &admin), backtest().to_string()).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(response_json(r).await["factors"][0]["cutpoints"], cuts);
    for invalid in [
        json!(null),
        json!(["0", "1", "2"]),
        json!(["0", "1", "2", "3", "4"]),
        json!(["0", 1, "2", "3"]),
        json!(["0", "1", "NaN", "3"]),
        json!(["0", "1.0000000000000001", "1", "3"]),
    ] {
        fs::write(dir.path().join("mode"), format!("cuts={invalid}")).unwrap();
        let r = send(&app, post(BACKTEST, &admin), backtest().to_string()).await;
        assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
        assert_no_store(&r);
    }
}

#[tokio::test]
async fn split_validation_preserves_losses_and_rejects_inconsistent_summary() {
    let (app, admin, dir) = fixture(None);
    fs::write(dir.path().join("mode"), "split").unwrap();
    let r = send(&app, post(BACKTEST, &admin), backtest().to_string()).await;
    assert_eq!(r.status(), StatusCode::OK);
    let result = response_json(r).await;
    assert_eq!(result["training_periods"], 9);
    assert_eq!(result["validation_periods"], 4);
    assert_eq!(result["validation_metrics"]["total_return"], "-0.03420608");
    assert_eq!(
        result["validation_metrics"]["sharpe"],
        "-2.5000000000000000000001"
    );
    assert_eq!(
        result["validation_metrics"]["sharpe"],
        result["validation_sharpe"]
    );
    for mode in [
        "split_bad",
        "split_mismatch",
        "split_missing",
        "split_zero",
        "split_null",
    ] {
        fs::write(dir.path().join("mode"), mode).unwrap();
        let r = send(&app, post(BACKTEST, &admin), backtest().to_string()).await;
        assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
        assert_no_store(&r);
    }
}

#[tokio::test]
async fn a_delayed_activation_retry_cannot_undo_a_later_stop() {
    let (app, admin, dir) = fixture(None);
    let req = || {
        Request::post(ACTIVATE)
            .header(header::AUTHORIZATION, &admin)
            .header(header::CONTENT_TYPE, "application/json")
            .header("Idempotency-Key", "select-this-version")
    };
    for _ in 0..2 {
        let r = send(&app, req(), activate().to_string()).await;
        assert_eq!(r.status(), StatusCode::OK);
    }
    let stop = send(&app, post(DEACTIVATE, &admin), activate().to_string()).await;
    assert_eq!(stop.status(), StatusCode::OK);
    let retry = send(&app, req(), activate().to_string()).await;
    assert_eq!(retry.status(), StatusCode::CONFLICT);
    assert_eq!(
        fs::read_to_string(dir.path().join("invoked")).unwrap(),
        "deactivate"
    );
}
