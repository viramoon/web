//! Exercises the public blog through a real web process and disposable PostgreSQL.
use super::database::{Cluster, Server, checked, expect_http, http_fixture, web};
use reqwest::{Client, Method, StatusCode, header};
use serde_json::{Value, json};
use std::process::Stdio;

const POSTS: &str = "/api/v1/blog/posts";
const BODY: &str = "First synthetic paragraph.\n\n<em>This is plain text.</em>";

async fn get(client: &Client, url: &str, status: StatusCode) -> Value {
    let response = client.get(url).send().await.unwrap();
    assert_eq!(response.status(), status, "{url}");
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    response.json().await.unwrap()
}

#[tokio::test]
async fn published_blog_posts_are_public_and_do_not_leak_unpublished_content() {
    let pg = Cluster::create();
    let (public, port, base, client) = http_fixture();
    checked(web(&pg, public.path(), port).arg("migrate"));
    let _server = Server(
        web(&pg, public.path(), port)
            .arg("serve")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    expect_http(&client, &format!("{base}/healthz/ready"), 200).await;
    let list = format!("{base}{POSTS}");
    assert_eq!(
        get(&client, &list, StatusCode::OK).await,
        json!({"items": [], "next_offset": null})
    );

    checked(pg.client("psql").args([
        "-Xq", "-v", "ON_ERROR_STOP=1", "-d", "web_test_db", "-c",
        &format!("INSERT INTO blog.posts (slug, title, summary, author, body, status, published_at) VALUES
            ('newer-b', 'Synthetic beta', 'Beta summary', 'Fixture author', 'Beta body', 'published', '2000-01-02 00:00:00+00'),
            ('newer-a', 'Synthetic alpha', 'Alpha summary', 'Fixture author', $body${BODY}$body$, 'published', '2000-01-02 00:00:00+00'),
            ('older', 'Synthetic older', 'Older summary', 'Fixture author', 'Older body', 'published', '2000-01-01 00:00:00+00'),
            ('draft', 'Synthetic draft', 'Draft summary', 'Fixture author', 'Private draft body', 'draft', NULL),
            ('future', 'Synthetic future', 'Future summary', 'Fixture author', 'Private scheduled body', 'published', now() + interval '1 day')")
    ]));

    let first = get(&client, &format!("{list}?limit=2"), StatusCode::OK).await;
    assert_eq!(first["next_offset"], 2);
    let items = first["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(
        items[0],
        json!({"slug": "newer-a", "title": "Synthetic alpha", "summary": "Alpha summary",
                              "author": "Fixture author", "published_at": "2000-01-02T00:00:00Z"})
    );
    assert_eq!(items[1]["slug"], "newer-b");
    assert!(items[1].get("body").is_none());
    let last = get(&client, &format!("{list}?limit=2&offset=2"), StatusCode::OK).await;
    assert_eq!(last["next_offset"], Value::Null);
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["items"][0]["slug"], "older");

    let detail = get(&client, &format!("{list}/newer-a"), StatusCode::OK).await;
    let mut expected = items[0].clone();
    expected["body"] = BODY.into();
    assert_eq!(detail, expected);

    let missing = get(&client, &format!("{list}/missing"), StatusCode::NOT_FOUND).await;
    assert_eq!(missing["error"]["code"], "blog_post_not_found");
    for slug in ["draft", "future", "Bad--Slug", "newer%2Fa"] {
        assert_eq!(
            get(&client, &format!("{list}/{slug}"), StatusCode::NOT_FOUND).await,
            missing
        );
    }

    for (method, url) in [
        (Method::POST, list.clone()),
        (Method::PUT, format!("{list}/newer-a")),
        (Method::PATCH, format!("{list}/newer-a")),
        (Method::DELETE, format!("{list}/newer-a")),
    ] {
        assert_eq!(
            client.request(method, url).send().await.unwrap().status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }
    for query in [
        "limit=0",
        "limit=101",
        "offset=-1",
        "offset=10001",
        "offset=abc",
        "status=draft",
    ] {
        let error = get(
            &client,
            &format!("{list}?{query}"),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
        assert_eq!(error["error"]["code"], "invalid_blog_pagination");
    }
    assert_eq!(
        get(
            &client,
            &format!("{list}?limit=100&offset=10000"),
            StatusCode::OK
        )
        .await,
        json!({"items": [], "next_offset": null})
    );

    checked(pg.client("psql").args([
        "-Xq",
        "-v",
        "ON_ERROR_STOP=1",
        "-d",
        "web_test_db",
        "-c",
        "UPDATE blog.posts SET status = 'draft', published_at = NULL WHERE slug = 'newer-a'",
    ]));
    assert_eq!(
        get(&client, &format!("{list}/newer-a"), StatusCode::NOT_FOUND).await,
        missing
    );
    let remaining = get(&client, &list, StatusCode::OK).await;
    assert_eq!(remaining["items"].as_array().unwrap().len(), 2);
    assert_eq!(remaining["items"][0]["slug"], "newer-b");
    assert_eq!(remaining["next_offset"], Value::Null);

    pg.stop();
    for url in [list.clone(), format!("{list}/newer-b")] {
        let error = get(&client, &url, StatusCode::SERVICE_UNAVAILABLE).await;
        assert_eq!(error["error"]["code"], "blog_unavailable");
        assert_eq!(error["error"]["message"], "Blog is temporarily unavailable");
    }
}

#[test]
fn blog_openapi_registers_only_public_read_operations() {
    let doc = web::openapi();
    for (path, operation) in [
        (POSTS, "list_blog_posts"),
        ("/api/v1/blog/posts/{slug}", "get_blog_post"),
    ] {
        let methods = doc["paths"][path].as_object().unwrap();
        assert_eq!(methods.len(), 1);
        assert_eq!(methods["get"]["operationId"], operation);
        assert!(methods["get"].get("security").is_none());
    }
}
