use super::*;
use std::os::unix::fs::PermissionsExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn private_intent_and_permission_require_reauthenticated_host_and_same_site_session() {
    let (mut state, token, dir) = test_state(None);
    let path = dir.path().join("host");
    std::fs::create_dir(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = path.join("holder.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    let config = Arc::make_mut(&mut state.config);
    config.ops.production_dir = Some(path);
    config.holder_enabled = true;
    let app = router(state);
    let login = send(
        &app,
        Request::post(ADMIN_SESSION)
            .header(header::AUTHORIZATION, token.clone())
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
    let post = || {
        Request::post("/manage/production/action").header(header::CONTENT_TYPE, "application/json")
    };
    let commands = [
        (
            "market-intent",
            json!({"operation":"preview","generation":""}),
        ),
        (
            "market-permission",
            json!({"purpose":"archive","operation":"revoke","value":""}),
        ),
    ];
    for (name, args) in commands {
        let body = json!({"action":name, "args":args, "revision":"current","confirmation":"test-confirmation"}).to_string();
        for rejected in [
            post().header(header::ORIGIN, ORIGIN),
            post()
                .header(header::ORIGIN, ORIGIN)
                .header(header::AUTHORIZATION, token.clone()),
            post()
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, &cookie),
            post()
                .header(header::ORIGIN, "https://other.example.test")
                .header(header::COOKIE, &cookie)
                .header(CSRF_HEADER, csrf),
        ] {
            let denied = send(&app, rejected, body.clone()).await;
            assert!(denied.status().is_client_error(), "{name}");
            assert_no_store(&denied);
        }
        let allowed = post()
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, &cookie)
            .header(CSRF_HEADER, csrf);
        let host = async {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut bytes = String::new();
            client.read_to_string(&mut bytes).await.unwrap();
            let packet: Value = serde_json::from_str(&bytes).unwrap();
            assert_eq!(packet["action"], name);
            assert_eq!(packet["args"], args);
            assert_eq!(packet["binding"].as_str().unwrap().len(), 64);
            assert_eq!(packet["confirmation"], "test-confirmation");
            assert!(!bytes.contains(&cookie) && !bytes.contains(csrf));
            client.write_all(br#"{"error":"changed"}"#).await.unwrap();
        };
        let (reply, ()) = tokio::time::timeout(Duration::from_secs(4), async {
            tokio::join!(send(&app, allowed, body), host)
        })
        .await
        .unwrap();
        assert_eq!(reply.status(), StatusCode::CONFLICT);
        assert_no_store(&reply);
        assert_eq!(response_json(reply).await, json!({"error":"changed"}));
    }
}
