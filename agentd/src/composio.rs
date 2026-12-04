//! Gmail with nothing to set up: no password, no app password, no Google Cloud project.
//! Composio (a separate company) holds the Google sign-in. The Pi signs in to Composio the
//! way Composio's own command-line tool does (a link the human approves, usually one tap with
//! "Continue with Google"), then asks it for a "connect Gmail" link, which is Google's own
//! Allow page. Mail calls go through Composio's pass-through to the normal Gmail API, so the
//! Pi's own Gmail client (inbox watch, read, reply, drafts) works unchanged.
use anyhow::{bail, Context};
use serde_json::{json, Value};
use std::time::Duration;

pub const DASHBOARD: &str = "https://dashboard.composio.dev";

fn api() -> String {
    if cfg!(test) { if let Ok(u) = std::env::var("PIAGENT_TEST_COMPOSIO") { return u; } }
    "https://backend.composio.dev/api/v3.1".into()
}
fn s<'a>(v: &'a Value, k: &str) -> &'a str { v[k].as_str().unwrap_or("") }

/// What a call through Composio needs. The key lives in the root-only accounts file.
#[derive(Clone, Debug, Default)]
pub struct Route { pub key: String, pub org: String, pub project: String, pub user: String, pub account: String }

impl Route {
    fn headers(&self, rq: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let mut rq = rq.header("x-user-api-key", &self.key).header("Accept", "application/json");
        if !self.org.is_empty() { rq = rq.header("x-org-id", &self.org); }
        if !self.project.is_empty() { rq = rq.header("x-project-id", &self.project); }
        rq
    }
}

/// The answer of a Composio call; errors carry Composio's own message, never the key.
async fn answer(rq: reqwest::RequestBuilder) -> anyhow::Result<Value> {
    let r = rq.timeout(Duration::from_secs(40)).send().await.map_err(|e| e.without_url())?;
    let st = r.status();
    // mail answers can be big, but not unbounded
    let (text, _) = crate::tools::sys::limited_body(r, 16 << 20).await;
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if st.as_u16() == 401 || st.as_u16() == 403 { return Err(crate::remote_mcp::NeedsAuth(String::new()).into()); }
    if !st.is_success() { bail!("Composio answered {}: {}", st.as_u16(), s(&v["error"], "message").chars().take(300).collect::<String>()); }
    Ok(v)
}

/// Start a sign-in: an id to ask about, the page the human approves it on, and the code that page shows.
pub async fn login_start(http: &reqwest::Client) -> anyhow::Result<(String, String, String)> {
    let v = answer(http.post(format!("{}/cli/create-session", api())).json(&json!({"scope": "user"}))).await?;
    let id = s(&v, "id").to_string();
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') { bail!("Composio sent no sign-in session"); }
    let code: String = s(&v, "code").chars().filter(|c| c.is_ascii_alphanumeric()).take(12).collect();
    Ok((id.clone(), format!("{DASHBOARD}/?cliKey={id}"), code))
}

/// One look whether the human approved; then the sign-in itself (key, workspace, project, user).
pub async fn login_poll(http: &reqwest::Client, id: &str) -> anyhow::Result<Option<(Route, String)>> {
    let v = answer(http.get(format!("{}/cli/get-session", api())).query(&[("id", id)])).await?;
    let key = s(&v, "api_key");
    if key.is_empty() {
        if ["expired", "failed", "rejected"].contains(&s(&v, "status")) { bail!("the Composio sign-in {}; start again", s(&v, "status")); }
        return Ok(None);
    }
    let mut r = Route { key: key.into(), ..Default::default() };
    let info = answer(r.headers(http.get(format!("{}/auth/session/info", api())))).await?;
    r.org = s(&info["project"]["org"], "id").to_string();
    if r.org.is_empty() { bail!("Composio named no workspace for this sign-in"); }
    // the personal project that `composio link` uses: its connections belong to this user
    let p = answer(r.headers(http.post(format!("{}/org/consumer/project/resolve", api())))).await?;
    r.project = s(&p, "project_nano_id").to_string();
    r.user = s(&p, "consumer_user_id").to_string();
    if r.project.is_empty() || r.user.is_empty() { bail!("Composio did not say where your connections live"); }
    let who = [s(&info["org_member"], "email"), s(&info["project"], "email")].into_iter().find(|x| !x.is_empty()).unwrap_or("").to_string();
    Ok(Some((r, who)))
}

/// Google's Allow page for one more account of an app (toolkit), e.g. "gmail".
pub async fn link(http: &reqwest::Client, r: &Route, toolkit: &str) -> anyhow::Result<String> {
    let ses = answer(r.headers(http.post(format!("{}/tool_router/session", api()))).json(&json!({"user_id": r.user, "manage_connections": {"enable": true}}))).await?;
    let sid = s(&ses, "session_id");
    if sid.is_empty() || !sid.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') { bail!("Composio sent no session"); }
    // another account of the same app needs a name of its own
    let alias = format!("pi-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let v = answer(r.headers(http.post(format!("{}/tool_router/session/{sid}/link", api()))).json(&json!({"toolkit": toolkit, "alias": alias}))).await?;
    let url = s(&v, "redirect_url");
    if !url.starts_with("https://") { bail!("Composio sent no sign-in page"); }
    Ok(url.into())
}

/// The working connections of an app, newest first: their ids.
pub async fn active(http: &reqwest::Client, r: &Route, toolkit: &str) -> anyhow::Result<Vec<String>> {
    let v = answer(r.headers(http.get(format!("{}/connected_accounts", api())))
        .query(&[("user_ids", r.user.as_str()), ("toolkit_slugs", toolkit), ("statuses", "ACTIVE"), ("limit", "50")])).await?;
    Ok(v["items"].as_array().into_iter().flatten().map(|x| s(x, "id").to_string()).filter(|x| !x.is_empty()).collect())
}

/// A call to the app's own API through Composio: (the app's HTTP status, its answer).
pub async fn proxy(http: &reqwest::Client, r: &Route, method: &str, url: &str, body: Option<Value>, if_match: &str) -> anyhow::Result<(u16, Value)> {
    let mut req = json!({"endpoint": url, "method": method, "connected_account_id": r.account, "user_id": r.user});
    if let Some(b) = body { req["body"] = b; }
    if !if_match.is_empty() { req["parameters"] = json!([{"in": "header", "name": "If-Match", "value": if_match}]); }
    let v = answer(r.headers(http.post(format!("{}/tools/execute/proxy", api()))).json(&req)).await?;
    let st = v["status"].as_u64().context("unexpected answer from Composio")? as u16;
    Ok((st, v["data"].clone()))
}

#[cfg(test)]
pub mod fake {
    //! A stand-in for Composio and Gmail, Outlook and Google Calendar behind it, for the tests.
    use axum::{extract::{Query, State}, routing::{get, post}, Json, Router};
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    /// `inbox`: how many unread messages the fake Gmail lists (m0, m1, ...), 50 per page.
    pub struct World { pub approved: bool, pub accounts: Vec<(String, String)>, pub sent: Vec<Value>, pub links: Vec<String>, pub inbox: usize }
    pub type Shared = Arc<Mutex<World>>;

    fn key_ok(h: &axum::http::HeaderMap) -> bool { h.get("x-user-api-key").and_then(|v| v.to_str().ok()) == Some("uak_test_key_123") }

    pub async fn start() -> (String, Shared) {
        let w: Shared = Arc::default();
        let app = Router::new()
            .route("/cli/create-session", post(|| async { Json(json!({"id": "sess-1", "code": "F00D42", "status": "pending"})) }))
            .route("/cli/get-session", get(|State(w): State<Shared>, Query(q): Query<HashMap<String, String>>| async move {
                let ok = w.lock().unwrap().approved && q.get("id").map(|x| x == "sess-1").unwrap_or(false);
                Json(json!({"status": if ok { "linked" } else { "pending" }, "api_key": if ok { json!("uak_test_key_123") } else { Value::Null }}))
            }))
            .route("/auth/session/info", get(|h: axum::http::HeaderMap| async move {
                if !key_ok(&h) { return (axum::http::StatusCode::UNAUTHORIZED, Json(json!({}))); }
                (axum::http::StatusCode::OK, Json(json!({"project": {"email": "proj-1@composio.dev", "org": {"id": "ok_1"}}, "org_member": {"email": "me@example.com"}})))
            }))
            .route("/org/consumer/project/resolve", post(|| async { Json(json!({"project_nano_id": "pr_1", "consumer_user_id": "consumer-u1"})) }))
            .route("/tool_router/session", post(|| async { Json(json!({"session_id": "trs_1"})) }))
            .route("/tool_router/session/trs_1/link", post(|State(w): State<Shared>, Json(b): Json<Value>| async move {
                w.lock().unwrap().links.push(b["toolkit"].as_str().unwrap_or("").into());
                Json(json!({"redirect_url": "https://connect.composio.dev/link/lk_1"}))
            }))
            .route("/connected_accounts", get(|State(w): State<Shared>, h: axum::http::HeaderMap, Query(q): Query<HashMap<String, String>>| async move {
                assert!(key_ok(&h) && h.get("x-project-id").is_some());
                let app = q.get("toolkit_slugs").cloned().unwrap_or_default();
                Json(json!({"items": w.lock().unwrap().accounts.iter().filter(|(t, _)| *t == app).map(|(_, id)| json!({"id": id})).collect::<Vec<_>>()}))
            }))
            .route("/tools/execute/proxy", post(|State(w): State<Shared>, Json(b): Json<Value>| async move {
                assert_eq!(b["user_id"], "consumer-u1");
                let url = b["endpoint"].as_str().unwrap_or("").to_string();
                let ca = b["connected_account_id"].as_str().unwrap_or("").to_string();
                let data = if url == "https://graph.microsoft.com/v1.0/me" { json!({"mail": format!("{ca}@outlook.com")}) }
                    else if url.starts_with("https://graph.microsoft.com/v1.0/me/mailFolders/inbox/messages") { json!({"value": [{"id": "o1", "subject": "From Outlook", "from": {"emailAddress": {"address": "x@y.z"}}, "isRead": false}]}) }
                    else if url.starts_with("https://graph.microsoft.com/v1.0/me/calendarView") { json!({"value": [{"id": "ev1", "subject": "Standup", "start": {"dateTime": "2026-12-04T09:00:00.0000000"}, "end": {"dateTime": "2026-12-04T09:15:00.0000000"}}]}) }
                    else if url == "https://www.googleapis.com/calendar/v3/calendars/primary" { json!({"id": format!("{ca}@gmail.com")}) }
                    else if url.starts_with("https://www.googleapis.com/calendar/v3/calendars/primary/events?") { json!({"items": [{"id": "g1", "summary": "Dentist", "start": {"dateTime": "2026-12-04T10:00:00Z"}, "end": {"dateTime": "2026-12-04T11:00:00Z"}}]}) }
                    else if url.ends_with("/profile") { json!({"emailAddress": format!("{}@gmail.com", b["connected_account_id"].as_str().unwrap_or(""))}) }
                    else if url.contains("/messages/send") { w.lock().unwrap().sent.push(b["body"].clone()); json!({"id": "m9"}) }
                    else if url.contains("/messages?") {
                        let total = w.lock().unwrap().inbox;
                        if total == 0 { return Json(json!({"status": 200, "data": {"messages": [{"id": "m1"}]}})); }
                        let u = reqwest::Url::parse(&url).unwrap();
                        let start: usize = u.query_pairs().find(|(k, _)| k == "pageToken").and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
                        let end = (start + 50).min(total);
                        let mut r = json!({"messages": (start..end).map(|n| json!({"id": format!("m{n}")})).collect::<Vec<_>>()});
                        if end < total { r["nextPageToken"] = json!(end.to_string()); }
                        r
                    }
                    else if let Some(id) = url.split("/messages/").nth(1).map(|x| x.split('?').next().unwrap_or("").to_string()).filter(|x| x.len() > 1 && x.starts_with('m') && x[1..].chars().all(|c| c.is_ascii_digit())) {
                        json!({"id": id, "snippet": "hi", "labelIds": ["UNREAD"], "payload": {"headers": [{"name": "Subject", "value": if id == "m1" { "Hello".to_string() } else { format!("Mail {id}") }}, {"name": "From", "value": "a@b.c"}]}})
                    }
                    else { return Json(json!({"status": 404, "data": {"error": {"message": "not found"}}})) };
                Json(json!({"status": 200, "data": data}))
            }))
            .with_state(w.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (base, w)
    }
}
